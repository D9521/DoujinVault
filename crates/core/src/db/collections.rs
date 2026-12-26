//! User collections CRUD, favorite toggle, and consolidated library statistics.

use super::{Database, unix_now_secs};
use crate::error::DbError;
use crate::model::{Collection, LibraryStats};
use rusqlite::params;

impl Database {
    pub fn create_collection(&self, name: &str) -> Result<i64, DbError> {
        let trimmed = name.trim();
        if trimmed.is_empty() {
            return Err(DbError::InvalidQuery("收藏夾名稱不可為空".to_string()));
        }
        self.conn.execute(
            "INSERT INTO collections (name, created_at) VALUES (?1, ?2)",
            params![trimmed, unix_now_secs()],
        )?;
        Ok(self.conn.last_insert_rowid())
    }

    pub fn rename_collection(&self, id: i64, new_name: &str) -> Result<(), DbError> {
        let trimmed = new_name.trim();
        if trimmed.is_empty() {
            return Err(DbError::InvalidQuery("收藏夾名稱不可為空".to_string()));
        }
        self.conn.execute(
            "UPDATE collections SET name = ?1 WHERE id = ?2 AND name != ?1",
            params![trimmed, id],
        )?;
        Ok(())
    }

    pub fn delete_collection(&self, id: i64) -> Result<(), DbError> {
        self.conn
            .execute("DELETE FROM collections WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn list_collections(&self) -> Result<Vec<Collection>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT c.id, c.name, COUNT(cb.book_id) AS cnt
             FROM collections c
             LEFT JOIN collection_books cb ON cb.collection_id = c.id
             GROUP BY c.id
             ORDER BY c.id ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(Collection {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    book_count: r.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn add_book_to_collection(&self, collection_id: i64, book_id: i64) -> Result<(), DbError> {
        self.conn.execute(
            "INSERT OR IGNORE INTO collection_books (collection_id, book_id, added_at)
             VALUES (?1, ?2, ?3)",
            params![collection_id, book_id, unix_now_secs()],
        )?;
        Ok(())
    }

    pub fn remove_book_from_collection(
        &self,
        collection_id: i64,
        book_id: i64,
    ) -> Result<(), DbError> {
        self.conn.execute(
            "DELETE FROM collection_books WHERE collection_id = ?1 AND book_id = ?2",
            params![collection_id, book_id],
        )?;
        Ok(())
    }

    /// Quick-toggle favorite on grid card using the default favorites collection.
    pub fn toggle_default_favorite(&self, book_id: i64) -> Result<bool, DbError> {
        let fav_id = self.ensure_default_favorites_collection()?;
        let exists: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM collection_books WHERE collection_id = ?1 AND book_id = ?2",
            params![fav_id, book_id],
            |r| r.get(0),
        )?;
        if exists > 0 {
            self.remove_book_from_collection(fav_id, book_id)?;
            Ok(false)
        } else {
            self.add_book_to_collection(fav_id, book_id)?;
            Ok(true)
        }
    }

    /// Single-pass aggregate stats query over `books` plus `tags` count.
    pub fn get_stats(&self) -> Result<LibraryStats, DbError> {
        let (total_books, unmatched_books, pending_unmatched_books, not_found_books, recent_books) =
            self.conn.query_row(
                "SELECT
                    COUNT(*),
                    COALESCE(SUM(CASE WHEN metadata_status IN ('unmatched', 'tier0') THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN metadata_status IN ('unmatched', 'tier0') AND COALESCE(nh_not_found, 0) = 0 THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN nh_not_found = 1 THEN 1 ELSE 0 END), 0),
                    COALESCE(SUM(CASE WHEN last_read_at IS NOT NULL THEN 1 ELSE 0 END), 0)
                 FROM books",
                [],
                |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?, r.get(3)?, r.get(4)?)),
            )?;
        let total_tags: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM tags", [], |r| r.get(0))?;

        Ok(LibraryStats {
            total_books,
            unmatched_books,
            pending_unmatched_books,
            not_found_books,
            recent_books,
            total_tags,
        })
    }
}
