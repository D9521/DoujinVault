//! Lightweight local SQLite FTS5 `trigram` sidecar index (`eh_offline_fts.sqlite` in `data_dir`):
//! staleness inspection, atomic temp-file builder with batched transactions, and cooperative cancellation.

use super::schema::{DumpSchema, estimate_gallery_rows, open_readonly_dump, row_i64, row_str};
use super::tags::{extract_eh_thumb_sha1, extract_scan_row_artists, extract_scan_row_lang_badge};
use super::{OfflineSidecarProgress, OfflineSidecarReport, OfflineSidecarStatus};
use crate::error::MetadataError;
use crate::metadata::filename_parser::extract_title_preserving_inner_brackets;
use crate::metadata::online_fetcher::fold_hanzi_variants;
use rusqlite::{Connection, OpenFlags, params};
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Instant, UNIX_EPOCH};

const SIDECAR_SCHEMA_VERSION: &str = "1";
const BUILD_BATCH_SIZE: usize = 25_000;
const CANCEL_CHECK_STRIDE: u64 = 2_048;

struct SidecarBuildTarget<'a> {
    source_path: &'a Path,
    temp_path: &'a Path,
    src_size: u64,
    src_mtime_ms: u128,
    estimated_total: u64,
}

/// Default location for the local FTS5 trigram sidecar index inside `data_dir`
/// (strictly separated from any torrent/sync folder holding `api_dump.sqlite`).
pub fn default_sidecar_path(data_dir: &Path) -> PathBuf {
    data_dir.join("eh_offline_fts.sqlite")
}

/// Inspect the local FTS5 sidecar status against the configured `api_dump.sqlite`.
pub fn inspect_offline_sidecar(
    offline_db_path: &Path,
    sidecar_path: &Path,
) -> OfflineSidecarStatus {
    if !offline_db_path.is_file() {
        return OfflineSidecarStatus::NotConfigured;
    }
    if !sidecar_path.is_file() {
        return OfflineSidecarStatus::Missing;
    }
    let Some((src_size, src_mtime)) = read_file_fingerprint(offline_db_path) else {
        return OfflineSidecarStatus::NotConfigured;
    };
    let sidecar_bytes = std::fs::metadata(sidecar_path)
        .map(|m| m.len())
        .unwrap_or(0);
    let Ok(conn) = open_readonly_sidecar(sidecar_path) else {
        return OfflineSidecarStatus::Stale;
    };

    let version_ok = read_meta(&conn, "schema_version").as_deref() == Some(SIDECAR_SCHEMA_VERSION);
    let complete_ok = read_meta(&conn, "build_complete").as_deref() == Some("1");
    let path_ok = read_meta(&conn, "source_path").as_deref()
        == Some(offline_db_path.to_string_lossy().as_ref());
    let size_ok =
        read_meta(&conn, "source_file_size").and_then(|v| v.parse::<u64>().ok()) == Some(src_size);
    let mtime_ok =
        read_meta(&conn, "source_mtime_ms").and_then(|v| v.parse::<u128>().ok()) == Some(src_mtime);

    if version_ok && complete_ok && path_ok && size_ok && mtime_ok {
        OfflineSidecarStatus::Ready {
            indexed_rows: read_indexed_rows(&conn).unwrap_or(0),
            sidecar_bytes,
        }
    } else {
        OfflineSidecarStatus::Stale
    }
}

pub(crate) fn is_sidecar_fresh(offline_db_path: &Path, sidecar_path: &Path) -> bool {
    matches!(
        inspect_offline_sidecar(offline_db_path, sidecar_path),
        OfflineSidecarStatus::Ready { .. }
    )
}

pub(crate) fn open_readonly_sidecar(sidecar_path: &Path) -> Result<Connection, MetadataError> {
    let conn = Connection::open_with_flags(
        sidecar_path,
        OpenFlags::SQLITE_OPEN_READ_ONLY | OpenFlags::SQLITE_OPEN_NO_MUTEX,
    )
    .map_err(|e| MetadataError::OfflineDb(format!("無法開啟離線模糊索引: {e}")))?;
    let _ = conn.execute_batch("PRAGMA query_only = ON; PRAGMA cache_size = -16000;");
    Ok(conn)
}

pub(crate) fn read_indexed_rows(conn: &Connection) -> Option<u64> {
    read_meta(conn, "indexed_rows")?.parse::<u64>().ok()
}

/// Build or rebuild the compact local SQLite FTS5 `trigram` sidecar index from a read-only
/// `api_dump.sqlite`. Uses an atomic `.building` temp file, batched transactions, and
/// cooperative cancellation so aborting never leaves a corrupted index behind.
pub fn build_offline_sidecar_index<F>(
    offline_db_path: &Path,
    sidecar_path: &Path,
    cancel: Option<&AtomicBool>,
    mut on_progress: F,
) -> Result<OfflineSidecarReport, MetadataError>
where
    F: FnMut(OfflineSidecarProgress),
{
    let started = Instant::now();
    let (src_size, src_mtime_ms) = read_file_fingerprint(offline_db_path).ok_or_else(|| {
        MetadataError::OfflineDb(format!("離線庫檔案不存在：{}", offline_db_path.display()))
    })?;
    if let Some(parent) = sidecar_path.parent() {
        std::fs::create_dir_all(parent)
            .map_err(|e| MetadataError::OfflineDb(format!("無法建立索引目錄: {e}")))?;
    }

    let dump_conn = open_readonly_dump(offline_db_path)?;
    let schema = DumpSchema::probe(&dump_conn)?;
    let estimated_total = estimate_gallery_rows(&dump_conn, schema.table_name);

    let temp_path = sidecar_path.with_extension("sqlite.building");
    let _ = std::fs::remove_file(&temp_path);

    let target = SidecarBuildTarget {
        source_path: offline_db_path,
        temp_path: &temp_path,
        src_size,
        src_mtime_ms,
        estimated_total,
    };
    let build_res =
        populate_sidecar_temp_db(&dump_conn, &schema, &target, cancel, &mut on_progress);

    match build_res {
        Ok((indexed_rows, true)) => {
            let _ = std::fs::remove_file(&temp_path);
            Ok(OfflineSidecarReport {
                indexed_rows,
                cancelled: true,
                elapsed_ms: started.elapsed().as_millis() as u64,
            })
        }
        Ok((indexed_rows, false)) => {
            replace_sidecar_file(&temp_path, sidecar_path)?;
            Ok(OfflineSidecarReport {
                indexed_rows,
                cancelled: false,
                elapsed_ms: started.elapsed().as_millis() as u64,
            })
        }
        Err(err) => {
            let _ = std::fs::remove_file(&temp_path);
            Err(err)
        }
    }
}

fn populate_sidecar_temp_db<F>(
    dump_conn: &Connection,
    schema: &DumpSchema,
    target: &SidecarBuildTarget<'_>,
    cancel: Option<&AtomicBool>,
    on_progress: &mut F,
) -> Result<(u64, bool), MetadataError>
where
    F: FnMut(OfflineSidecarProgress),
{
    let mut sc_conn = Connection::open(target.temp_path)
        .map_err(|e| MetadataError::OfflineDb(format!("無法建立暫存索引檔: {e}")))?;
    init_sidecar_schema(&sc_conn)?;

    let sql = schema.build_scan_select_sql();
    let mut read_stmt = dump_conn
        .prepare(&sql)
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;
    let mut rows = read_stmt
        .query([])
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;

    let mut indexed_rows = 0u64;
    let mut batch_count = 0usize;
    let mut tx = sc_conn
        .transaction()
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;

    while let Some(row) = rows
        .next()
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?
    {
        if row_i64(row, 6) != 0 {
            continue;
        }
        indexed_rows += 1;
        if indexed_rows.is_multiple_of(CANCEL_CHECK_STRIDE)
            && cancel.is_some_and(|c| c.load(Ordering::Acquire))
        {
            drop(tx);
            return Ok((indexed_rows, true));
        }

        insert_sidecar_row(&tx, row, schema)?;
        batch_count += 1;
        if batch_count >= BUILD_BATCH_SIZE {
            tx.commit()
                .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;
            on_progress(OfflineSidecarProgress {
                indexed_rows,
                estimated_total_rows: target.estimated_total.max(indexed_rows),
            });
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                return Ok((indexed_rows, true));
            }
            tx = sc_conn
                .transaction()
                .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;
            batch_count = 0;
        }
    }

    tx.commit()
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;

    sc_conn
        .execute_batch(
            "CREATE INDEX IF NOT EXISTS idx_gi_sha1
             ON gallery_index(cover_sha1) WHERE cover_sha1 != '';",
        )
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;

    write_sidecar_meta(
        &sc_conn,
        target.source_path,
        target.src_size,
        target.src_mtime_ms,
        indexed_rows,
    )?;
    on_progress(OfflineSidecarProgress {
        indexed_rows,
        estimated_total_rows: indexed_rows,
    });
    Ok((indexed_rows, false))
}

fn insert_sidecar_row(
    tx: &rusqlite::Transaction<'_>,
    row: &rusqlite::Row<'_>,
    schema: &DumpSchema,
) -> Result<(), MetadataError> {
    const INSERT_IDX_SQL: &str = "INSERT OR REPLACE INTO gallery_index
        (gid, token, filecount, cover_sha1, title_clean, title_jpn_clean, artists_text, lang_badge, expunged)
        VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9)";
    const INSERT_FTS_SQL: &str =
        "INSERT INTO gallery_fts (rowid, title_clean, title_jpn_clean, artists_text)
        VALUES (?1, ?2, ?3, ?4)";

    let gid = row_i64(row, 0);
    let token = row_str(row, 10);
    let title_clean = extract_title_preserving_inner_brackets(row_str(row, 1));
    let title_jpn_raw = row_str(row, 2);
    let title_jpn_clean = if title_jpn_raw.trim().is_empty() {
        String::new()
    } else {
        extract_title_preserving_inner_brackets(title_jpn_raw)
    };
    let sha1 = extract_eh_thumb_sha1(row_str(row, 3)).unwrap_or("");
    let filecount = row_i64(row, 4).max(0);
    let expunged = i64::from(row_i64(row, 5) != 0);
    let artists_text = extract_scan_row_artists(row, schema).join("\n");
    let lang_badge = extract_scan_row_lang_badge(row, schema);

    let mut idx_stmt = tx
        .prepare_cached(INSERT_IDX_SQL)
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;
    idx_stmt
        .execute(params![
            gid,
            token,
            filecount,
            sha1,
            &title_clean,
            &title_jpn_clean,
            &artists_text,
            &lang_badge,
            expunged,
        ])
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;

    let fts_en = fold_hanzi_variants(&title_clean);
    let fts_jp = fold_hanzi_variants(&title_jpn_clean);
    let fts_art = fold_hanzi_variants(&artists_text);
    let mut fts_stmt = tx
        .prepare_cached(INSERT_FTS_SQL)
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;
    fts_stmt
        .execute(params![gid, fts_en, fts_jp, fts_art])
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;
    Ok(())
}

fn init_sidecar_schema(conn: &Connection) -> Result<(), MetadataError> {
    conn.execute_batch(
        "PRAGMA journal_mode = OFF;
         PRAGMA synchronous = OFF;
         PRAGMA temp_store = MEMORY;
         PRAGMA cache_size = -32000;

         CREATE TABLE meta (
             key TEXT PRIMARY KEY,
             value TEXT NOT NULL
         ) WITHOUT ROWID;

         CREATE TABLE gallery_index (
             gid INTEGER PRIMARY KEY,
             token TEXT NOT NULL,
             filecount INTEGER NOT NULL,
             cover_sha1 TEXT NOT NULL,
             title_clean TEXT NOT NULL,
             title_jpn_clean TEXT NOT NULL,
             artists_text TEXT NOT NULL,
             lang_badge TEXT NOT NULL,
             expunged INTEGER NOT NULL DEFAULT 0
         );

         CREATE VIRTUAL TABLE gallery_fts USING fts5(
             title_clean,
             title_jpn_clean,
             artists_text,
             content='',
             content_rowid='gid',
             tokenize='trigram'
         );",
    )
    .map_err(|e| MetadataError::OfflineDb(format!("初始化離線模糊索引結構失敗: {e}")))
}

fn write_sidecar_meta(
    conn: &Connection,
    source_path: &Path,
    src_size: u64,
    src_mtime_ms: u128,
    indexed_rows: u64,
) -> Result<(), MetadataError> {
    let pairs = [
        ("schema_version", SIDECAR_SCHEMA_VERSION.to_string()),
        ("source_path", source_path.to_string_lossy().into_owned()),
        ("source_file_size", src_size.to_string()),
        ("source_mtime_ms", src_mtime_ms.to_string()),
        ("indexed_rows", indexed_rows.to_string()),
        ("build_complete", "1".to_string()),
    ];
    for (k, v) in pairs {
        conn.execute(
            "INSERT OR REPLACE INTO meta (key, value) VALUES (?1, ?2)",
            params![k, v],
        )
        .map_err(|e| MetadataError::OfflineDb(e.to_string()))?;
    }
    Ok(())
}

fn replace_sidecar_file(temp_path: &Path, target_path: &Path) -> Result<(), MetadataError> {
    if target_path.exists() {
        std::fs::remove_file(target_path)
            .map_err(|e| MetadataError::OfflineDb(format!("無法覆寫舊版索引檔: {e}")))?;
    }
    std::fs::rename(temp_path, target_path)
        .map_err(|e| MetadataError::OfflineDb(format!("無法寫入最終索引檔: {e}")))
}

fn read_meta(conn: &Connection, key: &str) -> Option<String> {
    conn.query_row("SELECT value FROM meta WHERE key = ?1", [key], |r| {
        r.get::<_, String>(0)
    })
    .ok()
}

fn read_file_fingerprint(path: &Path) -> Option<(u64, u128)> {
    let meta = std::fs::metadata(path).ok()?;
    let mtime_ms = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map_or(0, |d| d.as_millis());
    Some((meta.len(), mtime_ms))
}
