//! Read-only external E-Hentai `api_dump.sqlite` connection, dynamic dual-schema probing
//! (modern split tag columns + legacy single `tags` column), SQL projection builders,
//! and O(1) primary-key gallery hydration.

use super::tags::{detect_lang_badge, parse_row_tags};
use crate::error::MetadataError;
use crate::metadata::apply_translation_dict;
use crate::model::{TagInput, TagNamespace};
use rusqlite::{Connection, OpenFlags, Row, params_from_iter};
use std::collections::{HashMap, HashSet};
use std::path::Path;

pub(crate) const SPLIT_TAG_COLUMNS: [(&str, TagNamespace); 11] = [
    ("artist", TagNamespace::Artist),
    ("group", TagNamespace::Group),
    ("parody", TagNamespace::Parody),
    ("character", TagNamespace::Character),
    ("female", TagNamespace::Female),
    ("male", TagNamespace::Male),
    ("language", TagNamespace::Language),
    ("mixed", TagNamespace::Mixed),
    ("other", TagNamespace::Other),
    ("cosplayer", TagNamespace::Other),
    ("rest", TagNamespace::Other),
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum DumpSchemaKind {
    SplitColumns,
    LegacySingleTags,
}

#[derive(Debug, Clone)]
pub(crate) struct DumpSchema {
    pub(crate) table_name: &'static str,
    pub(crate) kind: DumpSchemaKind,
    pub(crate) has_title_jpn: bool,
    pub(crate) has_category: bool,
    pub(crate) has_thumb: bool,
    pub(crate) has_filecount: bool,
    pub(crate) has_expunged: bool,
    pub(crate) has_removed: bool,
    pub(crate) present_split_cols: [bool; 11],
}

impl DumpSchema {
    /// Probe table name and column layout via `PRAGMA table_info`.
    pub(crate) fn probe(conn: &Connection) -> Result<Self, MetadataError> {
        let table_name = detect_gallery_table(conn)?;
        let cols = list_table_columns(conn, table_name)?;
        if !cols.contains("gid") || !cols.contains("title") {
            return Err(MetadataError::OfflineDb(format!(
                "離線庫資料表 {table_name} 缺少必要欄位 (gid / title)"
            )));
        }

        let mut present_split_cols = [false; 11];
        let mut any_split = false;
        for (idx, (col_name, _)) in SPLIT_TAG_COLUMNS.iter().enumerate() {
            if cols.contains(*col_name) {
                present_split_cols[idx] = true;
                any_split = true;
            }
        }

        let kind = if any_split {
            DumpSchemaKind::SplitColumns
        } else if cols.contains("tags") {
            DumpSchemaKind::LegacySingleTags
        } else {
            return Err(MetadataError::OfflineDb(format!(
                "離線庫資料表 {table_name} 找不到分欄標籤或 tags 欄位"
            )));
        };

        Ok(Self {
            table_name,
            kind,
            has_title_jpn: cols.contains("title_jpn"),
            has_category: cols.contains("category"),
            has_thumb: cols.contains("thumb"),
            has_filecount: cols.contains("filecount"),
            has_expunged: cols.contains("expunged"),
            has_removed: cols.contains("removed"),
            present_split_cols,
        })
    }

    /// Full SELECT projection (`0: gid .. 8: removed`, `9..20` split cols or `9` legacy tags).
    pub(crate) fn build_select_sql(&self, where_clause: Option<&str>) -> String {
        let mut cols = vec![
            r#""gid""#.to_string(),
            r#"COALESCE("token", '')"#.to_string(),
            r#"COALESCE("title", '')"#.to_string(),
            opt_text_col(self.has_title_jpn, "title_jpn"),
            opt_text_col(self.has_category, "category"),
            opt_text_col(self.has_thumb, "thumb"),
            opt_int_col(self.has_filecount, "filecount"),
            opt_int_col(self.has_expunged, "expunged"),
            opt_int_col(self.has_removed, "removed"),
        ];

        match self.kind {
            DumpSchemaKind::SplitColumns => {
                for (idx, (col_name, _)) in SPLIT_TAG_COLUMNS.iter().enumerate() {
                    cols.push(opt_text_col(self.present_split_cols[idx], col_name));
                }
            }
            DumpSchemaKind::LegacySingleTags => {
                cols.push(r#"COALESCE("tags", '')"#.to_string());
            }
        }

        let mut sql = format!("SELECT {} FROM \"{}\"", cols.join(", "), self.table_name);
        if let Some(clause) = where_clause {
            sql.push_str(" WHERE ");
            sql.push_str(clause);
        }
        sql
    }

    /// Lightweight 11-column SELECT for fast streaming scans (`0: gid, 1: title, 2: title_jpn,
    /// 3: thumb, 4: filecount, 5: expunged, 6: removed, 7: artist/tags, 8: group, 9: language,
    /// 10: token`).
    pub(crate) fn build_scan_select_sql(&self) -> String {
        let (c7, c8, c9) = match self.kind {
            DumpSchemaKind::SplitColumns => (
                opt_text_col(self.present_split_cols[0], "artist"),
                opt_text_col(self.present_split_cols[1], "group"),
                opt_text_col(self.present_split_cols[6], "language"),
            ),
            DumpSchemaKind::LegacySingleTags => (
                r#"COALESCE("tags", '')"#.to_string(),
                "''".to_string(),
                "''".to_string(),
            ),
        };
        format!(
            "SELECT \"gid\", COALESCE(\"title\", ''), {}, {}, {}, {}, {}, {c7}, {c8}, {c9}, \
             COALESCE(\"token\", '') FROM \"{}\"",
            opt_text_col(self.has_title_jpn, "title_jpn"),
            opt_text_col(self.has_thumb, "thumb"),
            opt_int_col(self.has_filecount, "filecount"),
            opt_int_col(self.has_expunged, "expunged"),
            opt_int_col(self.has_removed, "removed"),
            self.table_name,
        )
    }
}

fn opt_text_col(present: bool, name: &str) -> String {
    if present {
        format!(r#"COALESCE("{name}", '')"#)
    } else {
        "''".to_string()
    }
}

fn opt_int_col(present: bool, name: &str) -> String {
    if present {
        format!(r#"COALESCE("{name}", 0)"#)
    } else {
        "0".to_string()
    }
}

/// Owned representation of a hydrated gallery row from `api_dump.sqlite`.
#[derive(Debug, Clone)]
pub(crate) struct OwnedDumpGallery {
    pub(crate) gid: i64,
    pub(crate) token: String,
    pub(crate) title: String,
    pub(crate) title_jpn: String,
    pub(crate) filecount: u32,
    pub(crate) cover_url: String,
    pub(crate) tags: Vec<TagInput>,
    pub(crate) language_badge: String,
}

impl OwnedDumpGallery {
    pub(crate) fn source_url(&self) -> String {
        format_ehentai_url(self.gid, &self.token)
    }
}

pub(crate) fn format_ehentai_url(gid: i64, token: &str) -> String {
    if token.is_empty() {
        format!("https://e-hentai.org/g/{gid}/")
    } else {
        format!("https://e-hentai.org/g/{gid}/{token}/")
    }
}

/// Open external `api_dump.sqlite` strictly read-only with `immutable=1` URI semantics so
/// SQLite never writes `-wal` / `-shm` / `-journal` lock files alongside torrent-synced files.
pub(crate) fn open_readonly_dump(path: &Path) -> Result<Connection, MetadataError> {
    if !path.is_file() {
        return Err(MetadataError::OfflineDb(format!(
            "離線庫檔案不存在：{}",
            path.display()
        )));
    }

    let conn = match build_readonly_immutable_uri(path) {
        Some(uri) => Connection::open_with_flags(
            &uri,
            OpenFlags::SQLITE_OPEN_READ_ONLY
                | OpenFlags::SQLITE_OPEN_URI
                | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        )
        .or_else(|_| {
            Connection::open_with_flags(
                path,
                OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
            )
        }),
        None => Connection::open_with_flags(
            path,
            OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
        ),
    }
    .map_err(|e| MetadataError::OfflineDb(format!("無法開啟離線庫: {e}")))?;

    let _ = conn.execute_batch("PRAGMA query_only = ON; PRAGMA cache_size = -16000;");
    Ok(conn)
}

pub(crate) fn build_readonly_immutable_uri(path: &Path) -> Option<String> {
    let raw = path.to_str()?;
    let stripped = raw.strip_prefix(r"\\?\").unwrap_or(raw);
    let normalized = stripped.replace('\\', "/");

    let mut uri = String::with_capacity(normalized.len() + 36);
    if let Some(unc) = normalized.strip_prefix("//") {
        uri.push_str("file://");
        percent_encode_uri_path(unc, &mut uri);
    } else if normalized.starts_with('/') {
        uri.push_str("file://");
        percent_encode_uri_path(&normalized, &mut uri);
    } else {
        uri.push_str("file:///");
        percent_encode_uri_path(&normalized, &mut uri);
    }
    uri.push_str("?mode=ro&immutable=1");
    Some(uri)
}

fn percent_encode_uri_path(input: &str, out: &mut String) {
    for ch in input.chars() {
        match ch {
            '%' => out.push_str("%25"),
            '?' => out.push_str("%3F"),
            '#' => out.push_str("%23"),
            ' ' => out.push_str("%20"),
            _ => out.push(ch),
        }
    }
}

/// Fast O(1) row count estimate from `sqlite_stat1` or `MAX(rowid)`.
pub(crate) fn estimate_gallery_rows(conn: &Connection, table_name: &str) -> u64 {
    let stat_est = conn
        .query_row(
            "SELECT stat FROM sqlite_stat1 WHERE tbl = ?1 LIMIT 1",
            [table_name],
            |r| r.get::<_, String>(0),
        )
        .ok()
        .and_then(|s| s.split_whitespace().next()?.parse::<u64>().ok())
        .filter(|&n| n > 0);
    if let Some(n) = stat_est {
        return n;
    }

    let sql = format!("SELECT COALESCE(MAX(rowid), 0) FROM \"{table_name}\"");
    conn.query_row(&sql, [], |r| r.get::<_, i64>(0))
        .ok()
        .and_then(|n| u64::try_from(n).ok())
        .unwrap_or(0)
}

/// Zero-allocation `&str` borrow from a SQLite row text column.
pub(crate) fn row_str<'a>(row: &'a Row<'_>, idx: usize) -> &'a str {
    row.get_ref(idx)
        .ok()
        .and_then(|v| v.as_str().ok())
        .unwrap_or("")
}

pub(crate) fn row_i64(row: &Row<'_>, idx: usize) -> i64 {
    row.get_ref(idx)
        .ok()
        .and_then(|v| v.as_i64().ok())
        .unwrap_or(0)
}

pub(crate) fn read_owned_gallery(
    row: &Row<'_>,
    schema: &DumpSchema,
    translation_dict: Option<&HashMap<(TagNamespace, String), String>>,
) -> OwnedDumpGallery {
    let mut tags = parse_row_tags(row, schema);
    if let Some(dict) = translation_dict {
        apply_translation_dict(&mut tags, dict);
    }
    let language_badge = detect_lang_badge(&tags).unwrap_or_default();
    OwnedDumpGallery {
        gid: row_i64(row, 0),
        token: row_str(row, 1).to_string(),
        title: row_str(row, 2).to_string(),
        title_jpn: row_str(row, 3).to_string(),
        filecount: u32::try_from(row_i64(row, 6)).unwrap_or(0),
        cover_url: row_str(row, 5).to_string(),
        tags,
        language_badge,
    }
}

/// O(1) primary-key lookup of a single gallery by `gid`.
pub(crate) fn fetch_gallery_by_gid(
    conn: &Connection,
    schema: &DumpSchema,
    gid: i64,
    translation_dict: Option<&HashMap<(TagNamespace, String), String>>,
) -> Result<Option<OwnedDumpGallery>, MetadataError> {
    let sql = schema.build_select_sql(Some(r#""gid" = ?1"#));
    let mut stmt = conn
        .prepare(&sql)
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;
    let mut rows = stmt
        .query([gid])
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;
    let Some(row) = rows
        .next()
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?
    else {
        return Ok(None);
    };
    Ok(Some(read_owned_gallery(row, schema, translation_dict)))
}

/// Batch O(K) primary-key lookup of galleries by `gid` list.
pub(crate) fn fetch_galleries_by_gids(
    conn: &Connection,
    schema: &DumpSchema,
    gids: &[i64],
    translation_dict: Option<&HashMap<(TagNamespace, String), String>>,
) -> Result<HashMap<i64, OwnedDumpGallery>, MetadataError> {
    let mut out = HashMap::with_capacity(gids.len());
    if gids.is_empty() {
        return Ok(out);
    }
    for chunk in gids.chunks(500) {
        let placeholders = vec!["?"; chunk.len()].join(",");
        let clause = format!(r#""gid" IN ({placeholders})"#);
        let sql = schema.build_select_sql(Some(&clause));
        let mut stmt = conn
            .prepare(&sql)
            .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;
        let params: Vec<rusqlite::types::Value> = chunk
            .iter()
            .map(|&id| rusqlite::types::Value::Integer(id))
            .collect();
        let mut rows = stmt
            .query(params_from_iter(params.iter()))
            .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;
        while let Some(row) = rows
            .next()
            .map_err(|e| MetadataError::OfflineDb(e.to_string()))?
        {
            let gallery = read_owned_gallery(row, schema, translation_dict);
            out.insert(gallery.gid, gallery);
        }
    }
    Ok(out)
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

fn list_table_columns(
    conn: &Connection,
    table_name: &str,
) -> Result<HashSet<String>, MetadataError> {
    let pragma = format!(r#"PRAGMA table_info("{table_name}")"#);
    let mut stmt = conn
        .prepare(&pragma)
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;
    let rows = stmt
        .query_map([], |r| r.get::<_, String>(1))
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;
    let mut cols = HashSet::new();
    for col in rows.flatten() {
        cols.insert(col.to_ascii_lowercase());
    }
    Ok(cols)
}
