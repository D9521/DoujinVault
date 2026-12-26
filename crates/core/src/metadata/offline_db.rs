//! Tier 1 offline matcher against standard E-Hentai `api_dump.sqlite`.
//!
//! Uses O(unmatched_books) memory by indexing local unmatched books by `title_norm`
//! and streaming the external read-only SQLite dump once, cross-checking page count
//! (`±3` pages tolerance) and artist overlap.

use crate::db::{BookMetadataPatch, Database, UnmatchedBookRow};
use crate::error::MetadataError;
use crate::metadata::filename_parser::normalize_title;
use crate::metadata::{apply_translation_dict, language_tag_to_badge};
use crate::model::{MetadataStatus, TagInput, TagNamespace};
use rusqlite::{Connection, OpenFlags};
use std::collections::HashMap;
use std::path::Path;

const PAGE_COUNT_TOLERANCE: u32 = 3;

#[derive(Debug, Clone)]
pub struct OfflineMatchSummary {
    pub scanned_unmatched: usize,
    pub matched_count: usize,
}

#[derive(Debug, Clone)]
struct MatchedPayload {
    title: String,
    title_jp: String,
    source_url: String,
    tags: Vec<TagInput>,
    score: i32,
}

struct DumpGalleryRow {
    gid: i64,
    token: String,
    title: String,
    title_jpn: String,
    category: String,
    filecount: u32,
    tags_raw: String,
}

/// Match all `unmatched`/`tier0` books in `db` against an offline E-Hentai `api_dump.sqlite`.
pub fn run_offline_batch_match(
    db: &mut Database,
    offline_db_path: &Path,
    translation_dict: Option<&HashMap<(TagNamespace, String), String>>,
) -> Result<OfflineMatchSummary, MetadataError> {
    let unmatched = db
        .list_unmatched_books_including_not_found()
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;
    let scanned_unmatched = unmatched.len();
    if unmatched.is_empty() {
        return Ok(OfflineMatchSummary {
            scanned_unmatched: 0,
            matched_count: 0,
        });
    }

    let by_norm = index_unmatched_by_norm(unmatched);
    let best_matches = stream_dump_matches(offline_db_path, &by_norm, translation_dict)?;
    let matched_count = best_matches.len();
    apply_offline_matches_tx(db, best_matches)?;

    Ok(OfflineMatchSummary {
        scanned_unmatched,
        matched_count,
    })
}

fn index_unmatched_by_norm(
    unmatched: Vec<UnmatchedBookRow>,
) -> HashMap<String, Vec<UnmatchedBookRow>> {
    let mut by_norm: HashMap<String, Vec<UnmatchedBookRow>> = HashMap::new();
    for book in unmatched {
        if !book.title_norm.is_empty() {
            by_norm
                .entry(book.title_norm.clone())
                .or_default()
                .push(book);
        }
    }
    by_norm
}

fn stream_dump_matches(
    offline_db_path: &Path,
    by_norm: &HashMap<String, Vec<UnmatchedBookRow>>,
    translation_dict: Option<&HashMap<(TagNamespace, String), String>>,
) -> Result<HashMap<i64, MatchedPayload>, MetadataError> {
    let dump_conn = Connection::open_with_flags(
        offline_db_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| MetadataError::OfflineDb(format!("無法開啟離線庫: {e}")))?;

    let table_name = detect_gallery_table(&dump_conn)?;
    let query_sql = format!(
        "SELECT gid, token, title, COALESCE(title_jpn, ''), COALESCE(category, ''),
                COALESCE(filecount, 0), COALESCE(tags, '')
         FROM {table_name}"
    );
    let mut stmt = dump_conn
        .prepare(&query_sql)
        .map_err(|e| MetadataError::OfflineDb(format!("離線庫欄位格式不相容: {e}")))?;

    let rows = stmt
        .query_map([], |r| {
            Ok(DumpGalleryRow {
                gid: r.get::<_, i64>(0)?,
                token: r.get::<_, String>(1).unwrap_or_default(),
                title: r.get::<_, String>(2).unwrap_or_default(),
                title_jpn: r.get::<_, String>(3).unwrap_or_default(),
                category: r.get::<_, String>(4).unwrap_or_default(),
                filecount: u32::try_from(r.get::<_, i64>(5).unwrap_or(0)).unwrap_or(0),
                tags_raw: r.get::<_, String>(6).unwrap_or_default(),
            })
        })
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;

    let mut best_matches: HashMap<i64, MatchedPayload> = HashMap::new();
    for row_res in rows {
        let Ok(row) = row_res else {
            continue;
        };
        evaluate_dump_row(&row, by_norm, translation_dict, &mut best_matches);
    }
    Ok(best_matches)
}

fn evaluate_dump_row(
    row: &DumpGalleryRow,
    by_norm: &HashMap<String, Vec<UnmatchedBookRow>>,
    translation_dict: Option<&HashMap<(TagNamespace, String), String>>,
    best_matches: &mut HashMap<i64, MatchedPayload>,
) {
    let norm_en = normalize_title(&row.title);
    let norm_jp = normalize_title(&row.title_jpn);

    let mut candidates: Vec<&UnmatchedBookRow> = Vec::new();
    if let Some(list) = by_norm.get(&norm_en) {
        candidates.extend(list.iter());
    }
    if !norm_jp.is_empty()
        && norm_jp != norm_en
        && let Some(list) = by_norm.get(&norm_jp)
    {
        candidates.extend(list.iter());
    }
    if candidates.is_empty() {
        return;
    }

    let mut parsed_tags = parse_dump_tags(&row.tags_raw, &row.category);
    if let Some(dict) = translation_dict {
        apply_translation_dict(&mut parsed_tags, dict);
    }

    let dump_artists: Vec<&str> = parsed_tags
        .iter()
        .filter(|t| matches!(t.namespace, TagNamespace::Artist | TagNamespace::Group))
        .map(|t| t.name.as_str())
        .collect();

    for local in candidates {
        score_and_record_candidate(local, row, &dump_artists, &parsed_tags, best_matches);
    }
}

fn score_and_record_candidate(
    local: &UnmatchedBookRow,
    row: &DumpGalleryRow,
    dump_artists: &[&str],
    parsed_tags: &[TagInput],
    best_matches: &mut HashMap<i64, MatchedPayload>,
) {
    let page_diff = if local.page_count > 0 && row.filecount > 0 {
        local.page_count.abs_diff(row.filecount)
    } else {
        0
    };
    if page_diff > PAGE_COUNT_TOLERANCE {
        return;
    }

    let mut score = 100 - (page_diff as i32) * 10;
    let artist_hit = local.artists.iter().any(|la| {
        let low = la.to_ascii_lowercase();
        dump_artists.iter().any(|da| *da == low)
    });
    if artist_hit {
        score += 50;
    }

    let should_replace = best_matches
        .get(&local.id)
        .is_none_or(|prev| score > prev.score);
    if !should_replace {
        return;
    }

    let source_url = if row.token.is_empty() {
        format!("https://e-hentai.org/g/{}/", row.gid)
    } else {
        format!("https://e-hentai.org/g/{}/{}/", row.gid, row.token)
    };
    best_matches.insert(
        local.id,
        MatchedPayload {
            title: row.title.clone(),
            title_jp: row.title_jpn.clone(),
            source_url,
            tags: parsed_tags.to_vec(),
            score,
        },
    );
}

fn apply_offline_matches_tx(
    db: &mut Database,
    best_matches: HashMap<i64, MatchedPayload>,
) -> Result<(), MetadataError> {
    if best_matches.is_empty() {
        return Ok(());
    }
    let patches: Vec<BookMetadataPatch> = best_matches
        .into_iter()
        .map(|(book_id, payload)| {
            let lang_badge = detect_lang_badge(&payload.tags);
            let title_norm = normalize_title(&payload.title);
            BookMetadataPatch {
                book_id,
                title: Some(payload.title),
                title_jp: Some(payload.title_jp),
                title_norm: Some(title_norm),
                language_badge: lang_badge,
                source_url: Some(payload.source_url),
                status: MetadataStatus::Tier1,
                tags: payload.tags,
                replace_existing_tags: false,
            }
        })
        .collect();

    db.apply_book_metadata_batch(&patches)
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))
}

fn detect_gallery_table(conn: &Connection) -> Result<&'static str, MetadataError> {
    for candidate in ["gallery", "galleries", "gdata"] {
        let exists: i64 = conn
            .query_row(
                "SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?1",
                [candidate],
                |r| r.get(0),
            )
            .unwrap_or(0);
        if exists > 0 {
            return Ok(candidate);
        }
    }
    Err(MetadataError::OfflineDb(
        "離線庫中找不到 gallery / galleries / gdata 資料表".to_string(),
    ))
}

fn parse_dump_tags(raw: &str, category: &str) -> Vec<TagInput> {
    let mut tags = Vec::new();
    let trimmed = raw.trim();

    let raw_list: Vec<String> = if trimmed.starts_with('[') {
        serde_json::from_str::<Vec<String>>(trimmed).unwrap_or_default()
    } else if !trimmed.is_empty() {
        trimmed
            .split(',')
            .map(|s| s.trim().trim_matches('"').to_string())
            .filter(|s| !s.is_empty())
            .collect()
    } else {
        Vec::new()
    };

    for item in raw_list {
        if let Some((ns_str, name)) = item.split_once(':') {
            let ns = TagNamespace::from_str_loose(ns_str).unwrap_or(TagNamespace::Other);
            tags.push(TagInput::new(ns, name));
        } else {
            tags.push(TagInput::new(TagNamespace::Other, item));
        }
    }

    if !category.trim().is_empty() {
        tags.push(TagInput::new(TagNamespace::Category, category));
    }

    tags
}

fn detect_lang_badge(tags: &[TagInput]) -> Option<String> {
    tags.iter()
        .filter(|t| t.namespace == TagNamespace::Language)
        .find_map(|t| language_tag_to_badge(&t.name).map(str::to_string))
}
