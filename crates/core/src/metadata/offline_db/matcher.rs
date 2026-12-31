//! Three-path fused local offline matching engine over E-Hentai `api_dump.sqlite`:
//! - Path 0: Exact 40-char cover SHA-1 match from `thumb` URL (highest priority, zero false positives)
//! - Path 1: Stripped core title exact match (bracket stripping + Hanzi variant folding + vol-1 equiv)
//! - Path 2: Page-bucket (`±5`) + L1 Bloom-filtered CJK 3-gram / ASCII 4-gram posting prefilter +
//!   N-gram fuzzy reranking with strict volume-conflict and generic-platform guards.

use super::index::{
    LocalBookIndex, LocalBookTarget, PAGE_BUCKET_TOLERANCE, evaluate_fuzzy_title_alignment,
    exact_short_title_guard, extract_row_title_norms, fast_strip_and_fold_into,
    has_bilingual_separator, passes_fuzzy_auto_threshold, push_discriminative_grams_filtered,
    row_matches_any_artist, strip_trailing_vol_one, verify_exact_norm_alignment,
};
use super::scan_state::{
    BestCandidate, CandidateRankKey, DumpScanRowMeta, LazyRowMeta, RowView, ScanAccumulator,
    SidecarRowMeta,
};
use super::schema::{
    DumpSchema, OwnedDumpGallery, estimate_gallery_rows, fetch_galleries_by_gids,
    open_readonly_dump, row_i64, row_str,
};
use super::tags::{detect_lang_badge, extract_eh_thumb_sha1};
use super::{OfflineMatchKind, OfflineMatchProgress, OfflineMatchSummary, OfflineMatchedEntry};
use crate::db::{BookMetadataPatch, Database};
use crate::error::MetadataError;
use crate::metadata::filename_parser::normalize_title;
use crate::metadata::online_fetcher::{
    PoolIdfIndex, continuous_page_score, has_hanzi, language_priority_rank,
};
use crate::model::{MetadataStatus, TagNamespace};
use rusqlite::Connection;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::Instant;

const SHA1_MAX_PAGE_DIFF_STRICT: u32 = 5;
const SHA1_MAX_PAGE_DIFF_LOOSE: u32 = 15;
const CANCEL_CHECK_STRIDE: u64 = 2_048;
const PROGRESS_REPORT_STRIDE: u64 = 16_384;

/// Run the full three-path offline batch matcher with optional sidecar acceleration,
/// cancellation flag, and progress callback.
pub(crate) fn execute_offline_batch_match<F>(
    db: &mut Database,
    offline_db_path: &Path,
    sidecar_path: Option<&Path>,
    translation_dict: Option<&HashMap<(TagNamespace, String), String>>,
    cancel: Option<&AtomicBool>,
    mut on_progress: F,
) -> Result<OfflineMatchSummary, MetadataError>
where
    F: FnMut(OfflineMatchProgress),
{
    let started = Instant::now();
    let unmatched = db
        .list_unmatched_books_including_not_found()
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;
    let scanned_unmatched = unmatched.len();
    if unmatched.is_empty() {
        return Ok(OfflineMatchSummary::empty(
            started.elapsed().as_millis() as u64,
            false,
        ));
    }

    let index = LocalBookIndex::build(unmatched);
    let dump_conn = open_readonly_dump(offline_db_path)?;
    let schema = DumpSchema::probe(&dump_conn)?;

    let mut acc = ScanAccumulator::new(&index);
    let cancelled = if let Some(sc_path) = sidecar_path
        && super::sidecar::is_sidecar_fresh(offline_db_path, sc_path)
    {
        scan_via_sidecar(sc_path, &mut acc, cancel, &mut on_progress)?
    } else {
        scan_via_dump(&dump_conn, &schema, &mut acc, cancel, &mut on_progress)?
    };

    if cancelled {
        let mut summary = OfflineMatchSummary::empty(started.elapsed().as_millis() as u64, true);
        summary.scanned_unmatched = scanned_unmatched;
        return Ok(summary);
    }

    hydrate_and_apply_winners(db, &dump_conn, &schema, &acc, translation_dict, started)
}

fn scan_via_dump<F>(
    dump_conn: &Connection,
    schema: &DumpSchema,
    acc: &mut ScanAccumulator<'_>,
    cancel: Option<&AtomicBool>,
    on_progress: &mut F,
) -> Result<bool, MetadataError>
where
    F: FnMut(OfflineMatchProgress),
{
    let estimated_total = estimate_gallery_rows(dump_conn, schema.table_name);
    let sql = schema.build_scan_select_sql();
    let mut stmt = dump_conn
        .prepare(&sql)
        .map_err(|e| MetadataError::OfflineDb(format!("離線庫欄位格式不相容: {e}")))?;
    let mut rows = stmt
        .query([])
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;

    let mut scanned_rows = 0u64;
    while let Some(row) = rows
        .next()
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?
    {
        scanned_rows += 1;
        if scanned_rows.is_multiple_of(CANCEL_CHECK_STRIDE)
            && cancel.is_some_and(|c| c.load(Ordering::Acquire))
        {
            return Ok(true);
        }

        let view = RowView {
            gid: row_i64(row, 0),
            title: row_str(row, 1),
            title_jpn: row_str(row, 2),
            filecount: u32::try_from(row_i64(row, 4)).unwrap_or(0),
            cover_sha1: extract_eh_thumb_sha1(row_str(row, 3)),
            expunged: row_i64(row, 5) != 0,
            removed: row_i64(row, 6) != 0,
        };
        let mut meta = DumpScanRowMeta {
            row,
            schema,
            artists_cache: None,
            lang_cache: None,
        };
        evaluate_row(&view, &mut meta, acc);

        if scanned_rows.is_multiple_of(PROGRESS_REPORT_STRIDE) {
            on_progress(OfflineMatchProgress {
                scanned_rows,
                estimated_total_rows: estimated_total.max(scanned_rows),
                matched_so_far: acc.matched_so_far,
                sha1_hits: acc.sha1_hits,
            });
        }
    }

    on_progress(OfflineMatchProgress {
        scanned_rows,
        estimated_total_rows: scanned_rows,
        matched_so_far: acc.matched_so_far,
        sha1_hits: acc.sha1_hits,
    });
    Ok(false)
}

fn scan_via_sidecar<F>(
    sidecar_path: &Path,
    acc: &mut ScanAccumulator<'_>,
    cancel: Option<&AtomicBool>,
    on_progress: &mut F,
) -> Result<bool, MetadataError>
where
    F: FnMut(OfflineMatchProgress),
{
    let sc_conn = super::sidecar::open_readonly_sidecar(sidecar_path)?;
    let estimated_total = super::sidecar::read_indexed_rows(&sc_conn).unwrap_or(0);
    let mut stmt = sc_conn
        .prepare(
            "SELECT gid, filecount, cover_sha1, title_clean, title_jpn_clean,
                    artists_text, lang_badge, expunged
             FROM gallery_index",
        )
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;
    let mut rows = stmt
        .query([])
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;

    let mut scanned_rows = 0u64;
    while let Some(row) = rows
        .next()
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?
    {
        scanned_rows += 1;
        if scanned_rows.is_multiple_of(CANCEL_CHECK_STRIDE)
            && cancel.is_some_and(|c| c.load(Ordering::Acquire))
        {
            return Ok(true);
        }
        let sha1_raw = row_str(row, 2);
        let view = RowView {
            gid: row_i64(row, 0),
            title: row_str(row, 3),
            title_jpn: row_str(row, 4),
            filecount: u32::try_from(row_i64(row, 1)).unwrap_or(0),
            cover_sha1: (!sha1_raw.is_empty()).then_some(sha1_raw),
            expunged: row_i64(row, 7) != 0,
            removed: false,
        };
        let mut meta = SidecarRowMeta {
            artists_raw: row_str(row, 5),
            lang: row_str(row, 6),
            artists_cache: None,
        };
        evaluate_row(&view, &mut meta, acc);

        if scanned_rows.is_multiple_of(PROGRESS_REPORT_STRIDE) {
            on_progress(OfflineMatchProgress {
                scanned_rows,
                estimated_total_rows: estimated_total.max(scanned_rows),
                matched_so_far: acc.matched_so_far,
                sha1_hits: acc.sha1_hits,
            });
        }
    }

    on_progress(OfflineMatchProgress {
        scanned_rows,
        estimated_total_rows: scanned_rows,
        matched_so_far: acc.matched_so_far,
        sha1_hits: acc.sha1_hits,
    });
    Ok(false)
}

fn evaluate_row<M: LazyRowMeta>(view: &RowView<'_>, meta: &mut M, acc: &mut ScanAccumulator<'_>) {
    if view.removed {
        return;
    }

    if let Some(sha1) = view.cover_sha1
        && let Some(book_indices) = acc.index.by_sha1.get(sha1)
    {
        for &book_idx in book_indices {
            evaluate_sha1_hit(book_idx, view, meta, acc);
        }
    }

    let in_page_bucket = view.filecount == 0
        || acc.index.has_zero_page_books
        || acc.index.by_page_bucket.contains_key(&view.filecount);
    if !in_page_bucket {
        return;
    }

    fast_strip_and_fold_into(view.title_jpn, &mut acc.scratch.norm_jp);
    fast_strip_and_fold_into(view.title, &mut acc.scratch.norm_en);
    if acc.scratch.norm_jp.is_empty() && acc.scratch.norm_en.is_empty() {
        return;
    }

    evaluate_exact_title_path(view, meta, acc);
    evaluate_fuzzy_path(view, meta, acc);
}

fn evaluate_sha1_hit<M: LazyRowMeta>(
    book_idx: usize,
    view: &RowView<'_>,
    meta: &mut M,
    acc: &mut ScanAccumulator<'_>,
) {
    let Some(local) = acc.index.books.get(book_idx) else {
        return;
    };
    let page_diff = compute_page_diff(local.page_count, view.filecount);
    if !sha1_page_plausible(local.page_count, view.filecount, page_diff) {
        return;
    }

    let row_has_hanzi = has_hanzi(view.title_jpn) || has_hanzi(view.title);
    let lang_rank = language_priority_rank(meta.lang_badge(), &local.lang_badge);
    let artist_hit = row_matches_any_artist(meta.artists(), view.title, view.title_jpn, local);

    let mut score = 95i32
        + match page_diff {
            0 => 14,
            1..=2 => 11,
            3..=SHA1_MAX_PAGE_DIFF_STRICT => 7,
            6..=SHA1_MAX_PAGE_DIFF_LOOSE => 2,
            _ => -4,
        }
        + language_score_bonus(lang_rank, 4);
    if row_has_hanzi {
        score += 6;
    }
    if artist_hit {
        score += 3;
    }
    if !view.expunged {
        score += 3;
    }

    acc.record_best(
        book_idx,
        BestCandidate {
            gid: view.gid,
            kind: OfflineMatchKind::CoverSha1,
            rank: CandidateRankKey {
                tier: 3,
                effective_score: score,
                has_hanzi: row_has_hanzi,
                lang_rank,
                not_expunged: !view.expunged,
                neg_page_diff: -(page_diff as i32),
                neg_gid: -view.gid,
            },
        },
    );
}

fn evaluate_exact_title_path<M: LazyRowMeta>(
    view: &RowView<'_>,
    meta: &mut M,
    acc: &mut ScanAccumulator<'_>,
) {
    acc.scratch.exact_visited.clear();
    let exact_map = &acc.index.by_exact_norm;
    if !acc.scratch.norm_jp.is_empty() {
        probe_exact_key(
            exact_map,
            &acc.scratch.norm_jp,
            &mut acc.scratch.exact_visited,
        );
    }
    if !acc.scratch.norm_en.is_empty() && acc.scratch.norm_en != acc.scratch.norm_jp {
        probe_exact_key(
            exact_map,
            &acc.scratch.norm_en,
            &mut acc.scratch.exact_visited,
        );
    }
    for raw in [view.title_jpn, view.title] {
        if !has_bilingual_separator(raw) {
            continue;
        }
        for piece in raw.split(['|', '｜', '～', '~', '―', '─']) {
            probe_bilingual_piece(
                exact_map,
                piece,
                &mut acc.scratch.piece_buf,
                &mut acc.scratch.exact_visited,
            );
        }
        if raw.contains(" _ ") {
            for piece in raw.split(" _ ") {
                probe_bilingual_piece(
                    exact_map,
                    piece,
                    &mut acc.scratch.piece_buf,
                    &mut acc.scratch.exact_visited,
                );
            }
        }
    }
    if acc.scratch.exact_visited.is_empty() {
        return;
    }

    let row_norms = extract_row_title_norms(view.title, view.title_jpn);
    let row_has_hanzi = has_hanzi(view.title_jpn) || has_hanzi(view.title);
    let visited_len = acc.scratch.exact_visited.len();
    for pos in 0..visited_len {
        let Some(&book_idx) = acc.scratch.exact_visited.get(pos) else {
            break;
        };
        if acc.current_tier(book_idx) >= 3 {
            continue;
        }
        let Some(local) = acc.index.books.get(book_idx) else {
            continue;
        };
        let page_diff = compute_page_diff(local.page_count, view.filecount);
        if local.page_count > 0 && view.filecount > 0 && page_diff > PAGE_BUCKET_TOLERANCE {
            continue;
        }
        let Some(matched_len) = verify_exact_norm_alignment(local, &row_norms) else {
            continue;
        };
        let artist_hit = row_matches_any_artist(meta.artists(), view.title, view.title_jpn, local);
        if !exact_short_title_guard(matched_len, artist_hit, page_diff) {
            continue;
        }

        let lang_rank = language_priority_rank(meta.lang_badge(), &local.lang_badge);
        let mut score = 80i32
            + continuous_page_score(local.page_count, view.filecount).round() as i32
            + language_score_bonus(lang_rank, 3);
        if artist_hit {
            score += 22;
        }
        if row_has_hanzi {
            score += 6;
        }
        if !view.expunged {
            score += 3;
        }

        acc.record_best(
            book_idx,
            BestCandidate {
                gid: view.gid,
                kind: OfflineMatchKind::ExactTitle,
                rank: CandidateRankKey {
                    tier: 2,
                    effective_score: score,
                    has_hanzi: row_has_hanzi,
                    lang_rank,
                    not_expunged: !view.expunged,
                    neg_page_diff: -(page_diff as i32),
                    neg_gid: -view.gid,
                },
            },
        );
    }
}

fn evaluate_fuzzy_path<M: LazyRowMeta>(
    view: &RowView<'_>,
    meta: &mut M,
    acc: &mut ScanAccumulator<'_>,
) {
    acc.scratch.row_grams.clear();
    if !acc.scratch.norm_jp.is_empty() {
        push_discriminative_grams_filtered(
            &acc.scratch.norm_jp,
            Some(acc.index),
            &mut acc.scratch.row_grams,
        );
    }
    if !acc.scratch.norm_en.is_empty() && acc.scratch.norm_en != acc.scratch.norm_jp {
        push_discriminative_grams_filtered(
            &acc.scratch.norm_en,
            Some(acc.index),
            &mut acc.scratch.row_grams,
        );
    }
    if acc.scratch.row_grams.len() < 2 {
        return;
    }

    acc.scratch.reset_fuzzy();
    acc.scratch.row_grams.sort_unstable();
    acc.scratch.row_grams.dedup();

    let fc = view.filecount;
    let gram_len = acc.scratch.row_grams.len();
    for pos in 0..gram_len {
        let Some(&key) = acc.scratch.row_grams.get(pos) else {
            break;
        };
        let Some(postings) = acc.index.gram_postings.get(&key) else {
            continue;
        };
        for &book_idx in postings {
            if acc.current_tier(book_idx) >= 2 {
                continue;
            }
            let local_pages = acc
                .index
                .book_page_counts
                .get(book_idx)
                .copied()
                .unwrap_or(0);
            if local_pages > 0 && fc > 0 && local_pages.abs_diff(fc) > PAGE_BUCKET_TOLERANCE {
                continue;
            }
            acc.scratch.bump(book_idx);
        }
    }

    let any_qualified = acc
        .scratch
        .touched
        .iter()
        .any(|&idx| acc.scratch.gram_hits.get(idx).copied().unwrap_or(0) >= 2);
    if !any_qualified {
        return;
    }

    let row_norms = extract_row_title_norms(view.title, view.title_jpn);
    let ctx = FuzzyRowContext {
        row_norms: &row_norms,
        view,
        idf: &PoolIdfIndex::empty(),
        row_has_hanzi: has_hanzi(view.title_jpn) || has_hanzi(view.title),
    };
    let touched_len = acc.scratch.touched.len();
    for pos in 0..touched_len {
        let Some(&book_idx) = acc.scratch.touched.get(pos) else {
            break;
        };
        if acc.scratch.gram_hits.get(book_idx).copied().unwrap_or(0) < 2 {
            continue;
        }
        let Some(local) = acc.index.books.get(book_idx) else {
            continue;
        };
        score_fuzzy_book_candidate(book_idx, local, &ctx, meta, acc);
    }
}

struct FuzzyRowContext<'a> {
    row_norms: &'a [String],
    view: &'a RowView<'a>,
    idf: &'a PoolIdfIndex,
    row_has_hanzi: bool,
}

fn score_fuzzy_book_candidate<M: LazyRowMeta>(
    book_idx: usize,
    local: &LocalBookTarget,
    ctx: &FuzzyRowContext<'_>,
    meta: &mut M,
    acc: &mut ScanAccumulator<'_>,
) {
    let page_diff = compute_page_diff(local.page_count, ctx.view.filecount);
    let artist_hit =
        row_matches_any_artist(meta.artists(), ctx.view.title, ctx.view.title_jpn, local);
    let align = evaluate_fuzzy_title_alignment(local, ctx.row_norms, ctx.idf);
    if !passes_fuzzy_auto_threshold(
        align,
        artist_hit,
        page_diff,
        local.page_count,
        ctx.view.filecount,
    ) {
        return;
    }

    let lang_rank = language_priority_rank(meta.lang_badge(), &local.lang_badge);
    let mut score = (align.eval.similarity * 55.0).round() as i32
        + continuous_page_score(local.page_count, ctx.view.filecount).round() as i32
        + language_score_bonus(lang_rank, 3);
    if artist_hit {
        score += 22;
    }
    if align.eval.strong_match {
        score += 8;
    }
    if ctx.row_has_hanzi {
        score += 6;
    }
    if !ctx.view.expunged {
        score += 3;
    }

    acc.record_best(
        book_idx,
        BestCandidate {
            gid: ctx.view.gid,
            kind: OfflineMatchKind::FuzzyNgram,
            rank: CandidateRankKey {
                tier: 1,
                effective_score: score,
                has_hanzi: ctx.row_has_hanzi,
                lang_rank,
                not_expunged: !ctx.view.expunged,
                neg_page_diff: -(page_diff as i32),
                neg_gid: -ctx.view.gid,
            },
        },
    );
}

fn hydrate_and_apply_winners(
    db: &mut Database,
    dump_conn: &Connection,
    schema: &DumpSchema,
    acc: &ScanAccumulator<'_>,
    translation_dict: Option<&HashMap<(TagNamespace, String), String>>,
    started: Instant,
) -> Result<OfflineMatchSummary, MetadataError> {
    let mut winning_gids: Vec<i64> = Vec::new();
    let mut seen_gids: HashSet<i64> = HashSet::new();
    for cand in acc.best.iter().flatten() {
        if seen_gids.insert(cand.gid) {
            winning_gids.push(cand.gid);
        }
    }

    let galleries = fetch_galleries_by_gids(dump_conn, schema, &winning_gids, translation_dict)?;
    let mut patches: Vec<BookMetadataPatch> = Vec::with_capacity(winning_gids.len());
    let mut matched_entries: Vec<OfflineMatchedEntry> = Vec::with_capacity(winning_gids.len());
    let mut matched_by_sha1 = 0usize;
    let mut matched_by_exact_title = 0usize;
    let mut matched_by_fuzzy = 0usize;

    for (book_idx, slot) in acc.best.iter().enumerate() {
        let Some(winner) = slot else {
            continue;
        };
        let Some(local) = acc.index.books.get(book_idx) else {
            continue;
        };
        let Some(gallery) = galleries.get(&winner.gid) else {
            continue;
        };

        match winner.kind {
            OfflineMatchKind::CoverSha1 => matched_by_sha1 += 1,
            OfflineMatchKind::ExactTitle => matched_by_exact_title += 1,
            OfflineMatchKind::FuzzyNgram => matched_by_fuzzy += 1,
        }

        let source_url = gallery.source_url();
        matched_entries.push(OfflineMatchedEntry {
            book_id: local.book_id,
            raw_filename: local.raw_filename.clone(),
            local_pages: local.page_count,
            matched_gid: gallery.gid,
            matched_title: gallery.title.clone(),
            matched_title_jp: gallery.title_jpn.clone(),
            matched_pages: gallery.filecount,
            source_url: source_url.clone(),
            match_kind: winner.kind,
        });
        patches.push(build_metadata_patch(local.book_id, gallery, source_url));
    }

    db.apply_book_metadata_batch(&patches)
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;

    Ok(OfflineMatchSummary {
        scanned_unmatched: acc.index.books.len(),
        matched_count: patches.len(),
        matched_by_sha1,
        matched_by_exact_title,
        matched_by_fuzzy,
        cancelled: false,
        elapsed_ms: started.elapsed().as_millis() as u64,
        matched_entries,
    })
}

fn build_metadata_patch(
    book_id: i64,
    gallery: &OwnedDumpGallery,
    source_url: String,
) -> BookMetadataPatch {
    let lang_badge = detect_lang_badge(&gallery.tags);
    let title_norm = normalize_title(&gallery.title);
    BookMetadataPatch {
        book_id,
        title: Some(gallery.title.clone()),
        title_jp: Some(gallery.title_jpn.clone()),
        title_norm: Some(title_norm),
        language_badge: lang_badge,
        source_url: Some(source_url),
        status: MetadataStatus::Tier1,
        tags: gallery.tags.clone(),
        replace_existing_tags: false,
    }
}

fn probe_bilingual_piece(
    exact_map: &HashMap<String, Vec<usize>>,
    piece: &str,
    buf: &mut String,
    out: &mut Vec<usize>,
) {
    fast_strip_and_fold_into(piece, buf);
    if !buf.is_empty() {
        probe_exact_key(exact_map, buf, out);
    }
}

fn language_score_bonus(lang_rank: u8, zh_bonus: i32) -> i32 {
    match lang_rank {
        3 => 6,
        2 => zh_bonus,
        1 => 1,
        _ => 0,
    }
}

fn compute_page_diff(local_pages: u32, row_pages: u32) -> u32 {
    if local_pages > 0 && row_pages > 0 {
        local_pages.abs_diff(row_pages)
    } else {
        0
    }
}

fn sha1_page_plausible(local_pages: u32, row_pages: u32, page_diff: u32) -> bool {
    if local_pages == 0 || row_pages == 0 || page_diff <= SHA1_MAX_PAGE_DIFF_LOOSE {
        return true;
    }
    let min_p = local_pages.min(row_pages);
    let max_p = local_pages.max(row_pages);
    min_p.saturating_mul(2) >= max_p
}

fn probe_exact_key(map: &HashMap<String, Vec<usize>>, norm: &str, out: &mut Vec<usize>) {
    collect_exact_indices(map, norm, out);
    if let Some(stem) = strip_trailing_vol_one(norm) {
        collect_exact_indices(map, stem, out);
    }
}

fn collect_exact_indices(map: &HashMap<String, Vec<usize>>, key: &str, out: &mut Vec<usize>) {
    let Some(list) = map.get(key) else {
        return;
    };
    for &idx in list {
        if !out.contains(&idx) {
            out.push(idx);
        }
    }
}
