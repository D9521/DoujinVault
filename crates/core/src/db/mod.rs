//! SQLite persistence layer (WAL, FTS5 trigram, reverse covering tag index).

mod batch_write;
mod benchmark;
mod bookmarks;
mod books;
mod books_write;
mod collections;
mod duplicates;
mod migrations;
pub mod query;
mod search_saved;
mod settings;
mod tags;

pub use books_write::BookMetadataPatch;

use crate::error::DbError;
use crate::model::{BookFormat, MetadataStatus, TagInput};
use rusqlite::{Connection, OptionalExtension, params};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const SCHEMA_SQL: &str = include_str!("schema.sql");
pub const DEFAULT_FAVORITES_COLLECTION: &str = "我的最愛";
pub(super) const MAX_SQL_LIMIT: usize = 100_000;

#[derive(Debug, Clone)]
pub struct NewBookRecord {
    pub file_path: String,
    pub file_format: BookFormat,
    pub file_size: u64,
    pub mtime_secs: i64,
    pub raw_filename: String,
    pub title: String,
    pub title_jp: String,
    pub title_norm: String,
    pub page_count: u32,
    pub cover_sha1: String,
    pub thumb_rel_path: String,
    pub language_badge: String,
    pub metadata_status: MetadataStatus,
    pub source_url: String,
    pub tags: Vec<TagInput>,
}

#[derive(Debug, Clone)]
pub struct FileFingerprint {
    pub id: i64,
    pub mtime_secs: i64,
    pub file_size: u64,
}

#[derive(Debug, Clone)]
pub struct BookThumbRow {
    pub id: i64,
    pub file_path: String,
    pub cover_page_index: u32,
    pub cover_sha1: String,
    pub thumb_rel_path: String,
}

#[derive(Debug, Clone)]
pub struct UnmatchedBookRow {
    pub id: i64,
    pub file_path: String,
    pub thumb_rel_path: String,
    pub raw_filename: String,
    pub title: String,
    pub title_norm: String,
    pub page_count: u32,
    pub cover_sha1: String,
    pub language_badge: String,
    pub artists: Vec<String>,
}

pub struct Database {
    pub(super) conn: Connection,
}

impl Database {
    pub fn open(path: &Path) -> Result<Self, DbError> {
        if let Some(parent) = path.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let conn = Connection::open(path)?;
        Self::init_connection(conn)
    }

    pub fn open_in_memory() -> Result<Self, DbError> {
        let conn = Connection::open_in_memory()?;
        Self::init_connection(conn)
    }

    fn init_connection(mut conn: Connection) -> Result<Self, DbError> {
        conn.execute_batch(
            "PRAGMA busy_timeout = 5000;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA cache_size = -16000;
             PRAGMA temp_store = MEMORY;",
        )?;
        conn.execute_batch(SCHEMA_SQL)?;
        migrations::run_migrations(&mut conn)?;

        let db = Self { conn };
        db.ensure_default_favorites_collection()?;
        Ok(db)
    }

    pub(super) fn ensure_default_favorites_collection(&self) -> Result<i64, DbError> {
        if let Some(existing_id) = self
            .conn
            .query_row(
                "SELECT id FROM collections WHERE name = ?1",
                params![DEFAULT_FAVORITES_COLLECTION],
                |row| row.get(0),
            )
            .optional()?
        {
            return Ok(existing_id);
        }

        let now = unix_now_secs();
        self.conn.execute(
            "INSERT OR IGNORE INTO collections (name, created_at) VALUES (?1, ?2)",
            params![DEFAULT_FAVORITES_COLLECTION, now],
        )?;
        let id: i64 = self.conn.query_row(
            "SELECT id FROM collections WHERE name = ?1",
            params![DEFAULT_FAVORITES_COLLECTION],
            |row| row.get(0),
        )?;
        Ok(id)
    }

    pub fn connection(&self) -> &Connection {
        &self.conn
    }

    /// Create a transactionally consistent, standalone copy of this SQLite database
    /// at `dest` using `VACUUM INTO` via a staging file. Refuses to overwrite an
    /// existing file at `dest`.
    pub fn backup_to_path(&self, dest: &Path) -> Result<(), crate::error::CoreError> {
        if dest.exists() {
            return Err(std::io::Error::new(
                std::io::ErrorKind::AlreadyExists,
                format!("目標資料庫已存在：{}", dest.display()),
            )
            .into());
        }
        if let Some(parent) = dest.parent() {
            std::fs::create_dir_all(parent)?;
        }
        let tmp_name = format!(
            "{}.migrating.tmp",
            dest.file_name()
                .and_then(|n| n.to_str())
                .unwrap_or("doujinvault.sqlite")
        );
        let tmp_path = dest.with_file_name(tmp_name);
        if tmp_path.exists() {
            let _ = std::fs::remove_file(&tmp_path);
        }

        let raw_tmp = tmp_path.to_string_lossy();
        let clean_tmp = raw_tmp.strip_prefix(r"\\?\").unwrap_or(&raw_tmp);
        if let Err(err) = self.conn.execute("VACUUM INTO ?1", params![clean_tmp]) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(DbError::from(err).into());
        }
        if let Err(err) = std::fs::rename(&tmp_path, dest) {
            let _ = std::fs::remove_file(&tmp_path);
            return Err(err.into());
        }
        Ok(())
    }
}

pub(super) fn clamp_sql_limit(limit: usize) -> i64 {
    limit.min(MAX_SQL_LIMIT) as i64
}

pub fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}
