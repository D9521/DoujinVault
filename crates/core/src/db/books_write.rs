//! Book mutation operations: scan upserts, renames, rating, progress, and metadata patches.

use super::tags::attach_tags_tx;
use super::{Database, NewBookRecord, unix_now_secs};
use crate::error::DbError;
use crate::model::{BookFormat, MetadataStatus, TagInput};
use rusqlite::{OptionalExtension, Transaction, params};

#[derive(Debug, Clone)]
pub struct BookMetadataPatch {
    pub book_id: i64,
    pub title: Option<String>,
    pub title_jp: Option<String>,
    pub title_norm: Option<String>,
    pub language_badge: Option<String>,
    pub source_url: Option<String>,
    pub status: MetadataStatus,
    pub tags: Vec<TagInput>,
    pub replace_existing_tags: bool,
}

struct MetadataUpdateRef<'a> {
    book_id: i64,
    title: Option<&'a str>,
    title_jp: Option<&'a str>,
    title_norm: Option<&'a str>,
    language_badge: Option<&'a str>,
    source_url: Option<&'a str>,
    status: MetadataStatus,
    tags: &'a [TagInput],
    replace_existing_tags: bool,
}

impl Database {
    pub fn upsert_book(&mut self, rec: &NewBookRecord) -> Result<i64, DbError> {
        let tx = self.conn.transaction()?;
        let book_id = upsert_book_tx(&tx, rec, unix_now_secs())?;
        tx.commit()?;
        Ok(book_id)
    }

    /// Upsert a batch of scanned books inside a single SQLite transaction to avoid per-book SSD syncs.
    pub fn upsert_books_batch(&mut self, recs: &[NewBookRecord]) -> Result<usize, DbError> {
        if recs.is_empty() {
            return Ok(0);
        }
        let tx = self.conn.transaction()?;
        let now = unix_now_secs();
        for rec in recs {
            upsert_book_tx(&tx, rec, now)?;
        }
        tx.commit()?;
        Ok(recs.len())
    }

    /// Update only the stored `file_path` when Windows root directory casing changed.
    pub fn update_book_file_path(&self, book_id: i64, new_path: &str) -> Result<(), DbError> {
        self.conn.execute(
            "UPDATE books SET file_path = ?1, updated_at = ?2 WHERE id = ?3 AND file_path != ?1",
            params![new_path, unix_now_secs(), book_id],
        )?;
        Ok(())
    }

    pub fn delete_books_by_ids(&mut self, ids: &[i64]) -> Result<usize, DbError> {
        if ids.is_empty() {
            return Ok(0);
        }
        let tx = self.conn.transaction()?;
        let mut deleted = 0usize;
        {
            let mut stmt = tx.prepare("DELETE FROM books WHERE id = ?1")?;
            for &id in ids {
                deleted += stmt.execute(params![id])?;
            }
        }
        tx.commit()?;
        Ok(deleted)
    }

    pub fn update_book_thumb_info(
        &self,
        book_id: i64,
        cover_sha1: &str,
        thumb_rel_path: &str,
    ) -> Result<(), DbError> {
        self.conn.execute(
            "UPDATE books SET cover_sha1 = ?1, thumb_rel_path = ?2, updated_at = ?3
             WHERE id = ?4 AND (cover_sha1 != ?1 OR thumb_rel_path != ?2)",
            params![cover_sha1, thumb_rel_path, unix_now_secs(), book_id],
        )?;
        Ok(())
    }

    /// Update a book's custom cover page index and regenerated thumbnail (`#14`).
    pub fn update_book_cover_page(
        &self,
        book_id: i64,
        cover_page_index: u32,
        cover_sha1: &str,
        thumb_rel_path: &str,
    ) -> Result<(), DbError> {
        self.conn.execute(
            "UPDATE books
             SET cover_page_index = ?1, cover_sha1 = ?2, thumb_rel_path = ?3, updated_at = ?4
             WHERE id = ?5",
            params![
                i64::from(cover_page_index),
                cover_sha1,
                thumb_rel_path,
                unix_now_secs(),
                book_id
            ],
        )?;
        Ok(())
    }

    pub fn rename_book_path_and_format(
        &self,
        book_id: i64,
        new_path: &str,
        new_filename: &str,
        new_format: BookFormat,
    ) -> Result<(), DbError> {
        self.conn.execute(
            "UPDATE books SET file_path = ?1, raw_filename = ?2, file_format = ?3, updated_at = ?4
             WHERE id = ?5",
            params![
                new_path,
                new_filename,
                new_format.as_str(),
                unix_now_secs(),
                book_id
            ],
        )?;
        Ok(())
    }

    pub fn set_book_rating(&self, book_id: i64, rating: u8) -> Result<(), DbError> {
        self.conn.execute(
            "UPDATE books SET rating = ?1, updated_at = ?2 WHERE id = ?3 AND rating != ?1",
            params![rating.min(5) as i64, unix_now_secs(), book_id],
        )?;
        Ok(())
    }

    pub fn update_read_progress(&self, book_id: i64, page: u32) -> Result<(), DbError> {
        let now = unix_now_secs();
        self.conn.execute(
            "UPDATE books SET last_read_page = ?1, last_read_at = ?2, updated_at = ?2
             WHERE id = ?3 AND (last_read_page != ?1 OR last_read_at IS NULL)",
            params![page as i64, now, book_id],
        )?;
        Ok(())
    }

    #[allow(clippy::too_many_arguments)]
    pub fn apply_book_metadata(
        &mut self,
        book_id: i64,
        title: Option<&str>,
        title_jp: Option<&str>,
        title_norm: Option<&str>,
        language_badge: Option<&str>,
        source_url: Option<&str>,
        status: MetadataStatus,
        tags: &[TagInput],
        replace_existing_tags: bool,
    ) -> Result<(), DbError> {
        let tx = self.conn.transaction()?;
        apply_book_metadata_tx(
            &tx,
            &MetadataUpdateRef {
                book_id,
                title,
                title_jp,
                title_norm,
                language_badge,
                source_url,
                status,
                tags,
                replace_existing_tags,
            },
            unix_now_secs(),
        )?;
        tx.commit()?;
        Ok(())
    }

    /// Apply multiple metadata patches inside a single SQLite transaction (used by offline batch match).
    pub fn apply_book_metadata_batch(
        &mut self,
        patches: &[BookMetadataPatch],
    ) -> Result<(), DbError> {
        if patches.is_empty() {
            return Ok(());
        }
        let tx = self.conn.transaction()?;
        let now = unix_now_secs();
        for p in patches {
            apply_book_metadata_tx(
                &tx,
                &MetadataUpdateRef {
                    book_id: p.book_id,
                    title: p.title.as_deref(),
                    title_jp: p.title_jp.as_deref(),
                    title_norm: p.title_norm.as_deref(),
                    language_badge: p.language_badge.as_deref(),
                    source_url: p.source_url.as_deref(),
                    status: p.status,
                    tags: &p.tags,
                    replace_existing_tags: p.replace_existing_tags,
                },
                now,
            )?;
        }
        tx.commit()?;
        Ok(())
    }

    pub fn mark_book_nh_not_found(&self, book_id: i64, not_found: bool) -> Result<(), DbError> {
        self.conn.execute(
            "UPDATE books SET nh_not_found = ?1, updated_at = ?2
             WHERE id = ?3 AND COALESCE(nh_not_found, 0) != ?1",
            params![i64::from(not_found), unix_now_secs(), book_id],
        )?;
        Ok(())
    }
}

fn upsert_book_tx(tx: &Transaction<'_>, rec: &NewBookRecord, now: i64) -> Result<i64, DbError> {
    let file_size_i64 = i64::try_from(rec.file_size).unwrap_or(i64::MAX);
    let existing_id: Option<i64> = tx
        .query_row(
            "SELECT id FROM books WHERE file_path = ?1",
            params![rec.file_path],
            |r| r.get(0),
        )
        .optional()?;

    let book_id = if let Some(id) = existing_id {
        tx.execute(
            "UPDATE books SET
                file_format = ?1, file_size = ?2, mtime_secs = ?3,
                raw_filename = ?4, page_count = ?5, cover_sha1 = ?6,
                thumb_rel_path = ?7, updated_at = ?8
             WHERE id = ?9",
            params![
                rec.file_format.as_str(),
                file_size_i64,
                rec.mtime_secs,
                rec.raw_filename,
                rec.page_count as i64,
                rec.cover_sha1,
                rec.thumb_rel_path,
                now,
                id,
            ],
        )?;
        id
    } else {
        tx.execute(
            "INSERT INTO books (
                file_path, file_format, file_size, mtime_secs, raw_filename,
                title, title_jp, title_norm, page_count, cover_sha1,
                thumb_rel_path, language_badge, metadata_status, source_url,
                imported_at, updated_at
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7, ?8, ?9, ?10, ?11, ?12, ?13, ?14, ?15, ?16)",
            params![
                rec.file_path,
                rec.file_format.as_str(),
                file_size_i64,
                rec.mtime_secs,
                rec.raw_filename,
                rec.title,
                rec.title_jp,
                rec.title_norm,
                rec.page_count as i64,
                rec.cover_sha1,
                rec.thumb_rel_path,
                rec.language_badge,
                rec.metadata_status.as_str(),
                rec.source_url,
                now,
                now,
            ],
        )?;
        tx.last_insert_rowid()
    };

    if existing_id.is_none() && !rec.tags.is_empty() {
        attach_tags_tx(tx, book_id, &rec.tags)?;
    }
    Ok(book_id)
}

fn apply_book_metadata_tx(
    tx: &Transaction<'_>,
    upd: &MetadataUpdateRef<'_>,
    now: i64,
) -> Result<(), DbError> {
    // Single UPDATE fires the FTS5 update trigger at most once per book.
    tx.execute(
        "UPDATE books SET
            title = COALESCE(?1, title),
            title_jp = COALESCE(?2, title_jp),
            title_norm = COALESCE(?3, title_norm),
            language_badge = COALESCE(?4, language_badge),
            source_url = COALESCE(?5, source_url),
            metadata_status = ?6,
            nh_not_found = 0,
            updated_at = ?7
         WHERE id = ?8",
        params![
            upd.title,
            upd.title_jp,
            upd.title_norm,
            upd.language_badge,
            upd.source_url,
            upd.status.as_str(),
            now,
            upd.book_id,
        ],
    )?;

    if upd.replace_existing_tags {
        tx.execute(
            "DELETE FROM book_tags WHERE book_id = ?1",
            params![upd.book_id],
        )?;
    }
    if !upd.tags.is_empty() {
        attach_tags_tx(tx, upd.book_id, upd.tags)?;
    }
    Ok(())
}
