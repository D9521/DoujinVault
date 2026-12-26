//! SQLite persistence layer (WAL, FTS5 trigram, reverse covering tag index).

mod benchmark;
mod books;
mod books_write;
mod collections;
pub mod query;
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
    pub cover_sha1: String,
    pub thumb_rel_path: String,
}

#[derive(Debug, Clone)]
pub struct UnmatchedBookRow {
    pub id: i64,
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

    fn init_connection(conn: Connection) -> Result<Self, DbError> {
        conn.execute_batch(
            "PRAGMA busy_timeout = 5000;
             PRAGMA journal_mode = WAL;
             PRAGMA synchronous = NORMAL;
             PRAGMA foreign_keys = ON;
             PRAGMA cache_size = -16000;
             PRAGMA temp_store = MEMORY;",
        )?;
        conn.execute_batch(SCHEMA_SQL)?;
        ensure_nh_not_found_column(&conn)?;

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
}

fn ensure_nh_not_found_column(conn: &Connection) -> Result<(), DbError> {
    let mut stmt = conn.prepare("PRAGMA table_info(books)")?;
    let has_col = stmt
        .query_map([], |r| r.get::<_, String>(1))?
        .filter_map(Result::ok)
        .any(|col| col == "nh_not_found");
    if !has_col {
        conn.execute(
            "ALTER TABLE books ADD COLUMN nh_not_found INTEGER NOT NULL DEFAULT 0",
            [],
        )?;
    }
    Ok(())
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
