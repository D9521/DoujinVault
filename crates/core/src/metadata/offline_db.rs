//! Tier 1 offline matcher against standard E-Hentai `api_dump.sqlite`.
//!
//! Uses O(unmatched_books) memory by indexing local unmatched books by `title_norm`
//! and streaming the external read-only SQLite dump once, cross-checking page count
//! (`±3` pages tolerance) and artist overlap.

use crate::db::{Database, UnmatchedBookRow};
use crate::error::MetadataError;
use crate::metadata::filename_parser::normalize_title;
use crate::model::{MetadataStatus, TagInput, TagNamespace};
use rusqlite::{Connection, OpenFlags};
use std::collections::HashMap;
use std::path::Path;

const PAGE_COUNT_TOLERANCE: i32 = 3;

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

    // Index local unmatched books by normalized title for O(1) lookup during streaming.
    let mut by_norm: HashMap<String, Vec<UnmatchedBookRow>> = HashMap::new();
    for book in unmatched {
        if !book.title_norm.is_empty() {
            by_norm.entry(book.title_norm.clone()).or_default().push(book);
        }
    }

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

    let mut best_matches: HashMap<i64, MatchedPayload> = HashMap::new();

    let rows = stmt
        .query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1).unwrap_or_default(),
                r.get::<_, String>(2).unwrap_or_default(),
                r.get::<_, String>(3).unwrap_or_default(),
                r.get::<_, String>(4).unwrap_or_default(),
                r.get::<_, i64>(5).unwrap_or(0) as u32,
                r.get::<_, String>(6).unwrap_or_default(),
            ))
        })
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;

    for row_res in rows {
        let Ok((gid, token, title, title_jpn, category, filecount, tags_raw)) = row_res else {
            continue;
        };

        let norm_en = normalize_title(&title);
        let norm_jp = normalize_title(&title_jpn);

        let mut candidate_books: Vec<&UnmatchedBookRow> = Vec::new();
        if let Some(list) = by_norm.get(&norm_en) {
            candidate_books.extend(list.iter());
        }
        if !norm_jp.is_empty()
            && norm_jp != norm_en
            && let Some(list) = by_norm.get(&norm_jp)
        {
            candidate_books.extend(list.iter());
        }

        if candidate_books.is_empty() {
            continue;
        }

        let mut parsed_tags = parse_dump_tags(&tags_raw, &category);
        if let Some(dict) = translation_dict {
            for t in &mut parsed_tags {
                if let Some(zh) = dict.get(&(t.namespace, t.name.clone())) {
                    t.name_zh = Some(zh.clone());
                }
            }
        }

        let dump_artists: Vec<&str> = parsed_tags
            .iter()
            .filter(|t| matches!(t.namespace, TagNamespace::Artist | TagNamespace::Group))
            .map(|t| t.name.as_str())
            .collect();

        for local in candidate_books {
            // Verify page count tolerance (±3 pages) when both counts are known
            let page_diff = if local.page_count > 0 && filecount > 0 {
                (local.page_count as i32 - filecount as i32).abs()
            } else {
                0
            };
            if page_diff > PAGE_COUNT_TOLERANCE {
                continue;
            }

            let mut score = 100 - page_diff * 10;
            if !local.artists.is_empty() {
                let artist_hit = local.artists.iter().any(|la| {
                    let low = la.to_ascii_lowercase();
                    dump_artists.iter().any(|da| *da == low)
                });
                if artist_hit {
                    score += 50;
                }
            }

            let replace = best_matches
                .get(&local.id)
                .is_none_or(|prev| score > prev.score);
            if replace {
                let source_url = if token.is_empty() {
                    format!("https://e-hentai.org/g/{gid}/")
                } else {
                    format!("https://e-hentai.org/g/{gid}/{token}/")
                };
                best_matches.insert(
                    local.id,
                    MatchedPayload {
                        title: title.clone(),
                        title_jp: title_jpn.clone(),
                        source_url,
                        tags: parsed_tags.clone(),
                        score,
                    },
                );
            }
        }
    }

    let matched_count = best_matches.len();
    for (book_id, payload) in best_matches {
        let lang_badge = detect_lang_badge(&payload.tags);
        let title_norm = normalize_title(&payload.title);
        db.apply_book_metadata(
            book_id,
            Some(&payload.title),
            Some(&payload.title_jp),
            Some(&title_norm),
            lang_badge.as_deref(),
            Some(&payload.source_url),
            MetadataStatus::Tier1,
            &payload.tags,
            false,
        )
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;
    }

    Ok(OfflineMatchSummary {
        scanned_unmatched,
        matched_count,
    })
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
    for t in tags {
        if t.namespace == TagNamespace::Language {
            match t.name.as_str() {
                "chinese" => return Some("中".to_string()),
                "english" => return Some("英".to_string()),
                "japanese" => return Some("日".to_string()),
                "korean" => return Some("韓".to_string()),
                _ => {}
            }
        }
    }
    None
}
