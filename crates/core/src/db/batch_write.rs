//! Single-transaction batch mutations for multi-selected books (SSD write-amplification guardrail).

use super::tags::attach_tags_tx;
use super::{Database, unix_now_secs};
use crate::error::DbError;
use crate::model::{TagInput, TagNamespace};
use rusqlite::params;

impl Database {
    pub fn batch_add_books_to_collection(
        &mut self,
        collection_id: i64,
        book_ids: &[i64],
    ) -> Result<usize, DbError> {
        if book_ids.is_empty() {
            return Ok(0);
        }
        let tx = self.conn.transaction()?;
        let now = unix_now_secs();
        let mut added = 0usize;
        {
            let mut stmt = tx.prepare(
                "INSERT OR IGNORE INTO collection_books (collection_id, book_id, added_at)
                 VALUES (?1, ?2, ?3)",
            )?;
            for &book_id in book_ids {
                added += stmt.execute(params![collection_id, book_id, now])?;
            }
        }
        tx.commit()?;
        Ok(added)
    }

    pub fn batch_remove_books_from_collection(
        &mut self,
        collection_id: i64,
        book_ids: &[i64],
    ) -> Result<usize, DbError> {
        if book_ids.is_empty() {
            return Ok(0);
        }
        let tx = self.conn.transaction()?;
        let mut removed = 0usize;
        {
            let mut stmt = tx.prepare(
                "DELETE FROM collection_books WHERE collection_id = ?1 AND book_id = ?2",
            )?;
            for &book_id in book_ids {
                removed += stmt.execute(params![collection_id, book_id])?;
            }
        }
        tx.commit()?;
        Ok(removed)
    }

    pub fn batch_set_books_rating(
        &mut self,
        book_ids: &[i64],
        rating: u8,
    ) -> Result<usize, DbError> {
        if book_ids.is_empty() {
            return Ok(0);
        }
        let clamped = i64::from(rating.min(5));
        let tx = self.conn.transaction()?;
        let now = unix_now_secs();
        let mut updated = 0usize;
        {
            let mut stmt = tx.prepare(
                "UPDATE books SET rating = ?1, updated_at = ?2 WHERE id = ?3 AND rating != ?1",
            )?;
            for &book_id in book_ids {
                updated += stmt.execute(params![clamped, now, book_id])?;
            }
        }
        tx.commit()?;
        Ok(updated)
    }

    pub fn batch_add_tags_to_books(
        &mut self,
        book_ids: &[i64],
        tags: &[TagInput],
    ) -> Result<usize, DbError> {
        if book_ids.is_empty() || tags.is_empty() {
            return Ok(0);
        }
        let tx = self.conn.transaction()?;
        for &book_id in book_ids {
            attach_tags_tx(&tx, book_id, tags)?;
        }
        tx.commit()?;
        Ok(book_ids.len())
    }

    pub fn batch_remove_tag_from_books(
        &mut self,
        book_ids: &[i64],
        namespace: TagNamespace,
        name: &str,
    ) -> Result<usize, DbError> {
        let clean = name.trim().to_ascii_lowercase();
        if book_ids.is_empty() || clean.is_empty() {
            return Ok(0);
        }
        let tx = self.conn.transaction()?;
        let mut removed = 0usize;
        {
            let mut stmt = tx.prepare(
                "DELETE FROM book_tags
                 WHERE book_id = ?1
                   AND tag_id IN (SELECT id FROM tags WHERE namespace = ?2 AND name = ?3)",
            )?;
            for &book_id in book_ids {
                removed += stmt.execute(params![book_id, namespace.as_str(), clean])?;
            }
        }
        tx.commit()?;
        Ok(removed)
    }
}
