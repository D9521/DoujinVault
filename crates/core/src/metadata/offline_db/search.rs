//! Single-book interactive offline fuzzy search (< 50ms via FTS5 `trigram` sidecar,
//! with direct streaming fallback) and O(1) primary-key gallery hydration by `gid`.

use super::OfflineSearchRequest;
use super::index::split_offline_title_pieces;
use super::schema::{
    DumpSchema, OwnedDumpGallery, fetch_galleries_by_gids, fetch_gallery_by_gid,
    format_ehentai_url, open_readonly_dump, row_i64, row_str,
};
use super::sidecar::{is_sidecar_fresh, open_readonly_sidecar};
use super::tags::{extract_eh_thumb_sha1, extract_row_artists, extract_row_lang_badge};
use crate::error::MetadataError;
use crate::metadata::filename_parser::extract_title_preserving_inner_brackets;
use crate::metadata::online_fetcher::{
    FetchedMetadata, MatchContext, canonical_title_norm, extract_censored_clean_segment,
    fold_hanzi_variants, kana_to_romaji_variants, normalize_artists, rerank_candidates,
    score_candidate_detailed, sort_candidates_prefer_hanzi,
};
use crate::model::{TagInput, TagNamespace};
use rusqlite::Connection;
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};

const CANCEL_CHECK_STRIDE: u64 = 2_048;
const MAX_RECALL_POOL: usize = 120;

#[derive(Debug, Clone)]
struct SidecarCandidateRow {
    gid: i64,
    token: String,
    filecount: u32,
    title_clean: String,
    title_jpn_clean: String,
    artists_text: String,
    lang_badge: String,
    hash_matched: bool,
}

/// Interactive single-book offline search returning Top-N (default 20) ranked candidates.
/// Uses the local FTS5 trigram sidecar (< 50ms) when available and fresh, or falls back to
/// a direct streaming scan of `api_dump.sqlite`.
pub fn search_offline_book_candidates(
    offline_db_path: &Path,
    sidecar_path: Option<&Path>,
    req: &OfflineSearchRequest<'_>,
    translation_dict: Option<&HashMap<(TagNamespace, String), String>>,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    let dump_conn = open_readonly_dump(offline_db_path)?;
    let schema = DumpSchema::probe(&dump_conn)?;

    let recalled = if let Some(sc_path) = sidecar_path
        && is_sidecar_fresh(offline_db_path, sc_path)
    {
        recall_from_sidecar(sc_path, req)?
    } else {
        recall_by_streaming(&dump_conn, &schema, req, cancel)?
    };

    if recalled.is_empty() {
        return Ok(Vec::new());
    }

    let mut candidates = rank_recalled_candidates(recalled, req);
    let max_results = req.max_results.clamp(1, 50);
    candidates.truncate(max_results);

    hydrate_top_previews(
        &dump_conn,
        &schema,
        &mut candidates,
        req.prehydrate_limit,
        translation_dict,
    )?;
    Ok(candidates)
}

/// O(1) primary-key lookup in `api_dump.sqlite` to hydrate full gallery metadata and
/// Chinese tag translations when the user clicks an offline candidate in the picker.
pub fn hydrate_offline_gallery_by_gid(
    offline_db_path: &Path,
    gid: i64,
    translation_dict: Option<&HashMap<(TagNamespace, String), String>>,
) -> Result<Option<FetchedMetadata>, MetadataError> {
    let dump_conn = open_readonly_dump(offline_db_path)?;
    let schema = DumpSchema::probe(&dump_conn)?;
    let Some(gallery) = fetch_gallery_by_gid(&dump_conn, &schema, gid, translation_dict)? else {
        return Ok(None);
    };
    Ok(Some(owned_gallery_to_fetched(gallery, 100, false)))
}

/// Extract the numeric gallery ID (`gid`) from an E-Hentai URL (`https://e-hentai.org/g/{gid}/{token}/`).
pub fn extract_ehentai_gid(source_url: &str) -> Option<i64> {
    let rest = source_url.split("/g/").nth(1)?;
    let gid_str = rest.split('/').next()?;
    gid_str.parse::<i64>().ok().filter(|&id| id > 0)
}

fn recall_from_sidecar(
    sidecar_path: &Path,
    req: &OfflineSearchRequest<'_>,
) -> Result<Vec<SidecarCandidateRow>, MetadataError> {
    let conn = open_readonly_sidecar(sidecar_path)?;
    let mut seen: HashSet<i64> = HashSet::new();
    let mut pool: Vec<SidecarCandidateRow> = Vec::new();

    let sha1 = req.cover_sha1.trim().to_ascii_lowercase();
    if sha1.len() == 40 {
        let mut stmt = conn
            .prepare(
                "SELECT gid, token, filecount, title_clean, title_jpn_clean, artists_text, lang_badge
                 FROM gallery_index
                 WHERE cover_sha1 = ?1
                 LIMIT 20",
            )
            .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;
        let mut rows = stmt
            .query([&sha1])
            .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;
        while let Some(r) = rows
            .next()
            .map_err(|e| MetadataError::OfflineDb(e.to_string()))?
        {
            let gid = row_i64(r, 0);
            if seen.insert(gid) {
                pool.push(read_sidecar_row(r, true));
            }
        }
    }

    let queries = build_sidecar_fts_queries(req);
    for q in &queries {
        if pool.len() >= MAX_RECALL_POOL {
            break;
        }
        let char_len = q.chars().count();
        if char_len >= 3 {
            run_fts5_recall_query(&conn, q, &mut seen, &mut pool)?;
        } else if char_len >= 2 {
            run_short_like_recall_query(&conn, q, &mut seen, &mut pool)?;
        }
    }

    Ok(pool)
}

fn run_fts5_recall_query(
    conn: &Connection,
    query: &str,
    seen: &mut HashSet<i64>,
    pool: &mut Vec<SidecarCandidateRow>,
) -> Result<(), MetadataError> {
    let escaped = escape_fts5_phrase(query);
    if escaped.is_empty() {
        return Ok(());
    }
    let mut stmt = conn
        .prepare(
            "SELECT g.gid, g.token, g.filecount, g.title_clean, g.title_jpn_clean,
                    g.artists_text, g.lang_badge
             FROM gallery_fts f
             JOIN gallery_index g ON g.gid = f.rowid
             WHERE gallery_fts MATCH ?1
             ORDER BY bm25(gallery_fts)
             LIMIT 60",
        )
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;
    let mut rows = stmt
        .query([&escaped])
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;
    while let Some(r) = rows
        .next()
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?
    {
        if pool.len() >= MAX_RECALL_POOL {
            break;
        }
        let gid = row_i64(r, 0);
        if seen.insert(gid) {
            pool.push(read_sidecar_row(r, false));
        }
    }
    Ok(())
}

fn run_short_like_recall_query(
    conn: &Connection,
    query: &str,
    seen: &mut HashSet<i64>,
    pool: &mut Vec<SidecarCandidateRow>,
) -> Result<(), MetadataError> {
    let like_pat = format!("%{}%", query.replace(['%', '_'], ""));
    let mut stmt = conn
        .prepare(
            "SELECT gid, token, filecount, title_clean, title_jpn_clean, artists_text, lang_badge
             FROM gallery_index
             WHERE title_clean LIKE ?1 OR title_jpn_clean LIKE ?1
             LIMIT 40",
        )
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;
    let mut rows = stmt
        .query([&like_pat])
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;
    while let Some(r) = rows
        .next()
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?
    {
        if pool.len() >= MAX_RECALL_POOL {
            break;
        }
        let gid = row_i64(r, 0);
        if seen.insert(gid) {
            pool.push(read_sidecar_row(r, false));
        }
    }
    Ok(())
}

fn recall_by_streaming(
    dump_conn: &Connection,
    schema: &DumpSchema,
    req: &OfflineSearchRequest<'_>,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<SidecarCandidateRow>, MetadataError> {
    let sha1 = req.cover_sha1.trim().to_ascii_lowercase();
    let queries = build_sidecar_fts_queries(req);
    let query_norms: Vec<String> = queries
        .iter()
        .map(|q| canonical_title_norm(q))
        .filter(|n| n.chars().count() >= 2)
        .collect();
    let query_trigrams = collect_query_trigrams(&query_norms);

    let sql = schema.build_select_sql(None);
    let mut stmt = dump_conn
        .prepare(&sql)
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;
    let mut rows = stmt
        .query([])
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;

    let mut scored_pool: Vec<(u32, SidecarCandidateRow)> = Vec::new();
    let mut scanned = 0u64;

    while let Some(row) = rows
        .next()
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?
    {
        if row_i64(row, 8) != 0 {
            continue;
        }
        scanned += 1;
        if scanned.is_multiple_of(CANCEL_CHECK_STRIDE)
            && cancel.is_some_and(|c| c.load(Ordering::Acquire))
        {
            break;
        }

        let hash_hit =
            sha1.len() == 40 && extract_eh_thumb_sha1(row_str(row, 5)).is_some_and(|h| h == sha1);
        let title_raw = row_str(row, 2);
        let title_jpn_raw = row_str(row, 3);
        let relevance = if hash_hit {
            10_000
        } else {
            quick_stream_relevance(title_raw, title_jpn_raw, &query_norms, &query_trigrams)
        };
        if relevance == 0 {
            continue;
        }

        let cand = SidecarCandidateRow {
            gid: row_i64(row, 0),
            token: row_str(row, 1).to_string(),
            filecount: u32::try_from(row_i64(row, 6)).unwrap_or(0),
            title_clean: extract_title_preserving_inner_brackets(title_raw),
            title_jpn_clean: if title_jpn_raw.trim().is_empty() {
                String::new()
            } else {
                extract_title_preserving_inner_brackets(title_jpn_raw)
            },
            artists_text: extract_row_artists(row, schema).join("\n"),
            lang_badge: extract_row_lang_badge(row, schema),
            hash_matched: hash_hit,
        };
        push_bounded_stream_candidate(&mut scored_pool, relevance, cand);
    }

    scored_pool.sort_by_key(|(rel, c)| (std::cmp::Reverse(*rel), c.gid));
    Ok(scored_pool.into_iter().map(|(_, c)| c).collect())
}

fn quick_stream_relevance(
    title_raw: &str,
    title_jpn_raw: &str,
    query_norms: &[String],
    query_trigrams: &HashSet<String>,
) -> u32 {
    let mut best = 0u32;
    for raw in [title_jpn_raw, title_raw] {
        if raw.trim().is_empty() {
            continue;
        }
        let norm = canonical_title_norm(raw);
        if norm.is_empty() {
            continue;
        }
        for qn in query_norms {
            if norm == *qn {
                return 5_000;
            }
            if norm.contains(qn.as_str()) || qn.contains(norm.as_str()) {
                best = best.max(2_000);
            }
        }
        if !query_trigrams.is_empty() {
            let hits = count_trigram_overlap(&norm, query_trigrams);
            if hits >= 2 {
                best = best.max(hits * 20);
            }
        }
    }
    best
}

fn push_bounded_stream_candidate(
    pool: &mut Vec<(u32, SidecarCandidateRow)>,
    relevance: u32,
    cand: SidecarCandidateRow,
) {
    if pool.len() < MAX_RECALL_POOL {
        pool.push((relevance, cand));
        return;
    }
    if let Some((min_idx, &(min_rel, _))) = pool.iter().enumerate().min_by_key(|(_, (r, _))| *r)
        && relevance > min_rel
        && let Some(slot) = pool.get_mut(min_idx)
    {
        *slot = (relevance, cand);
    }
}

fn rank_recalled_candidates(
    recalled: Vec<SidecarCandidateRow>,
    req: &OfflineSearchRequest<'_>,
) -> Vec<FetchedMetadata> {
    let local_title_norm = canonical_title_norm(req.title);
    let mut candidates: Vec<FetchedMetadata> = recalled
        .into_iter()
        .map(|row| {
            let temp_artist_tags: Vec<TagInput> = row
                .artists_text
                .split('\n')
                .map(str::trim)
                .filter(|s| !s.is_empty())
                .map(|a| TagInput::new(TagNamespace::Artist, a))
                .collect();
            let mut meta = FetchedMetadata {
                title: if row.title_clean.is_empty() {
                    row.title_jpn_clean.clone()
                } else {
                    row.title_clean
                },
                title_jp: row.title_jpn_clean,
                page_count: row.filecount,
                cover_url: String::new(),
                source_url: format_ehentai_url(row.gid, &row.token),
                source_name: if row.hash_matched {
                    "離線庫 (SHA-1)".to_string()
                } else {
                    "離線庫".to_string()
                },
                language_badge: row.lang_badge,
                confidence: 0,
                visual_verified: row.hash_matched,
                tags: temp_artist_tags,
            };
            if row.hash_matched {
                let hash_ctx = MatchContext {
                    local_title_norm: &local_title_norm,
                    local_pages: req.local_pages,
                    local_artists: req.artists,
                    local_lang: req.local_lang,
                    hash_matched: true,
                };
                meta.confidence = score_candidate_detailed(&meta, &hash_ctx);
            }
            meta
        })
        .collect();

    let ctx = MatchContext {
        local_title_norm: &local_title_norm,
        local_pages: req.local_pages,
        local_artists: req.artists,
        local_lang: req.local_lang,
        hash_matched: false,
    };
    rerank_candidates(&mut candidates, &ctx, req.extra_titles);
    sort_candidates_prefer_hanzi(&mut candidates, req.local_lang);
    candidates
}

fn hydrate_top_previews(
    dump_conn: &Connection,
    schema: &DumpSchema,
    candidates: &mut [FetchedMetadata],
    prehydrate_limit: usize,
    translation_dict: Option<&HashMap<(TagNamespace, String), String>>,
) -> Result<(), MetadataError> {
    let hydrate_count = prehydrate_limit.min(candidates.len());
    let gids: Vec<i64> = candidates
        .iter()
        .take(hydrate_count)
        .filter_map(|c| extract_ehentai_gid(&c.source_url))
        .collect();

    let hydrated_map = fetch_galleries_by_gids(dump_conn, schema, &gids, translation_dict)?;
    for (idx, cand) in candidates.iter_mut().enumerate() {
        if idx < hydrate_count {
            if let Some(gid) = extract_ehentai_gid(&cand.source_url)
                && let Some(full) = hydrated_map.get(&gid)
            {
                cand.title = full.title.clone();
                cand.title_jp = full.title_jpn.clone();
                cand.page_count = full.filecount;
                cand.cover_url = full.cover_url.clone();
                cand.source_url = full.source_url();
                cand.language_badge = full.language_badge.clone();
                cand.tags = full.tags.clone();
            }
        } else {
            cand.tags.clear();
        }
    }
    Ok(())
}

fn owned_gallery_to_fetched(
    gallery: OwnedDumpGallery,
    confidence: u8,
    visual_verified: bool,
) -> FetchedMetadata {
    let source_url = gallery.source_url();
    FetchedMetadata {
        title: gallery.title,
        title_jp: gallery.title_jpn,
        page_count: gallery.filecount,
        cover_url: gallery.cover_url,
        source_url,
        source_name: if visual_verified {
            "離線庫 (SHA-1)".to_string()
        } else {
            "離線庫".to_string()
        },
        language_badge: gallery.language_badge,
        confidence,
        visual_verified,
        tags: gallery.tags,
    }
}

fn build_sidecar_fts_queries(req: &OfflineSearchRequest<'_>) -> Vec<String> {
    let mut queries: Vec<String> = Vec::new();
    let mut push_q = |raw: &str| {
        let cleaned = fold_hanzi_variants(&extract_title_preserving_inner_brackets(raw));
        let trimmed = cleaned.trim();
        if trimmed.chars().count() >= 2 && !queries.iter().any(|e| e.eq_ignore_ascii_case(trimmed))
        {
            queries.push(trimmed.to_string());
        }
    };

    for piece in split_offline_title_pieces(req.title) {
        push_q(piece);
        for tok in extract_fts_core_tokens(piece) {
            push_q(&tok);
        }
    }
    if let Some(seg) = extract_censored_clean_segment(req.title) {
        push_q(&seg);
    }
    for extra in req.extra_titles {
        for piece in split_offline_title_pieces(extra) {
            push_q(piece);
            for tok in extract_fts_core_tokens(piece) {
                push_q(&tok);
            }
        }
    }
    for artist in normalize_artists(req.artists).into_iter().take(2) {
        push_q(&artist);
        for romaji in kana_to_romaji_variants(&artist) {
            push_q(&romaji);
        }
    }
    queries.truncate(8);
    queries
}

fn extract_fts_core_tokens(raw: &str) -> Vec<String> {
    let clean = extract_title_preserving_inner_brackets(raw);
    let mut tokens: Vec<String> = clean
        .split(|c: char| {
            c.is_whitespace()
                || matches!(
                    c,
                    '!' | '！' | '?' | '？' | '・' | '-' | '－' | ':' | '：' | '。' | '、' | ','
                )
        })
        .map(str::trim)
        .filter(|t| t.chars().count() >= 3)
        .map(ToString::to_string)
        .collect();
    tokens.sort_by_key(|t| std::cmp::Reverse(t.chars().count()));
    tokens.truncate(2);
    tokens
}

fn escape_fts5_phrase(raw: &str) -> String {
    let clean: String = raw
        .chars()
        .filter(|&c| !matches!(c, '"' | '\0' | '\r' | '\n'))
        .collect();
    let trimmed = clean.trim();
    if trimmed.is_empty() {
        String::new()
    } else {
        format!("\"{trimmed}\"")
    }
}

fn collect_query_trigrams(norms: &[String]) -> HashSet<String> {
    let mut set = HashSet::new();
    for norm in norms {
        let chars: Vec<char> = norm.chars().collect();
        for win in chars.windows(3) {
            let mut s = String::with_capacity(12);
            s.push(win[0]);
            s.push(win[1]);
            s.push(win[2]);
            set.insert(s);
        }
    }
    set
}

fn count_trigram_overlap(norm: &str, query_trigrams: &HashSet<String>) -> u32 {
    let chars: Vec<char> = norm.chars().collect();
    let mut seen: HashSet<&[char]> = HashSet::new();
    let mut hits = 0u32;
    let mut buf = String::with_capacity(12);
    for win in chars.windows(3) {
        if !seen.insert(win) {
            continue;
        }
        buf.clear();
        buf.push(win[0]);
        buf.push(win[1]);
        buf.push(win[2]);
        if query_trigrams.contains(&buf) {
            hits += 1;
        }
    }
    hits
}

fn read_sidecar_row(row: &rusqlite::Row<'_>, hash_matched: bool) -> SidecarCandidateRow {
    SidecarCandidateRow {
        gid: row_i64(row, 0),
        token: row_str(row, 1).to_string(),
        filecount: u32::try_from(row_i64(row, 2)).unwrap_or(0),
        title_clean: row_str(row, 3).to_string(),
        title_jpn_clean: row_str(row, 4).to_string(),
        artists_text: row_str(row, 5).to_string(),
        lang_badge: row_str(row, 6).to_string(),
        hash_matched,
    }
}
