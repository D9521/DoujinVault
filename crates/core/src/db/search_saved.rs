//! Bounded search history (max 20 entries) and saved smart collections (`#17`).

use super::{Database, unix_now_secs};
use crate::error::DbError;
use crate::model::{SearchHistoryEntry, SmartCollection};
use rusqlite::params;

const MAX_SEARCH_HISTORY_ITEMS: usize = 20;

impl Database {
    // ── Search History (Bounded to 20 Entries) ───────────────────────────────

    pub fn record_search_history(&mut self, raw_query: &str) -> Result<(), DbError> {
        let query = raw_query.trim();
        if query.is_empty() || query.len() > 256 {
            return Ok(());
        }
        let now = unix_now_secs();
        let tx = self.conn.transaction()?;
        tx.execute(
            "INSERT INTO search_history (query, used_at, use_count)
             VALUES (?1, ?2, 1)
             ON CONFLICT(query) DO UPDATE SET
                used_at = excluded.used_at,
                use_count = search_history.use_count + 1",
            params![query, now],
        )?;
        tx.execute(
            "DELETE FROM search_history
             WHERE query NOT IN (
                 SELECT query FROM search_history
                 ORDER BY used_at DESC
                 LIMIT ?1
             )",
            params![MAX_SEARCH_HISTORY_ITEMS as i64],
        )?;
        tx.commit()?;
        Ok(())
    }

    pub fn list_search_history(&self, limit: usize) -> Result<Vec<SearchHistoryEntry>, DbError> {
        let cap = limit.min(MAX_SEARCH_HISTORY_ITEMS) as i64;
        let mut stmt = self.conn.prepare(
            "SELECT query, used_at, use_count
             FROM search_history
             ORDER BY used_at DESC
             LIMIT ?1",
        )?;
        let rows = stmt
            .query_map(params![cap], |r| {
                Ok(SearchHistoryEntry {
                    query: r.get(0)?,
                    used_at: r.get(1)?,
                    use_count: r.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn delete_search_history_item(&self, query: &str) -> Result<(), DbError> {
        self.conn.execute(
            "DELETE FROM search_history WHERE query = ?1",
            params![query],
        )?;
        Ok(())
    }

    pub fn clear_search_history(&self) -> Result<(), DbError> {
        self.conn.execute("DELETE FROM search_history", [])?;
        Ok(())
    }

    // ── Smart Collections (Saved Filter Queries) ─────────────────────────────

    pub fn create_smart_collection(&self, name: &str, query_text: &str) -> Result<i64, DbError> {
        let clean_name = name.trim();
        let clean_query = query_text.trim();
        if clean_name.is_empty() {
            return Err(DbError::InvalidQuery("智慧收藏夾名稱不可為空".to_string()));
        }
        if clean_query.is_empty() {
            return Err(DbError::InvalidQuery("篩選條件不可為空".to_string()));
        }
        self.conn.execute(
            "INSERT INTO smart_collections (name, query_text, created_at)
             VALUES (?1, ?2, ?3)
             ON CONFLICT(name) DO UPDATE SET query_text = excluded.query_text",
            params![clean_name, clean_query, unix_now_secs()],
        )?;
        let id: i64 = self.conn.query_row(
            "SELECT id FROM smart_collections WHERE name = ?1",
            params![clean_name],
            |r| r.get(0),
        )?;
        Ok(id)
    }

    pub fn list_smart_collections(&self) -> Result<Vec<SmartCollection>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, query_text
             FROM smart_collections
             ORDER BY id ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(SmartCollection {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    query_text: r.get(2)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn rename_smart_collection(&self, id: i64, new_name: &str) -> Result<(), DbError> {
        let clean = new_name.trim();
        if clean.is_empty() {
            return Err(DbError::InvalidQuery("智慧收藏夾名稱不可為空".to_string()));
        }
        self.conn.execute(
            "UPDATE smart_collections SET name = ?1 WHERE id = ?2",
            params![clean, id],
        )?;
        Ok(())
    }

    pub fn delete_smart_collection(&self, id: i64) -> Result<(), DbError> {
        self.conn
            .execute("DELETE FROM smart_collections WHERE id = ?1", params![id])?;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn search_history_caps_at_20_and_deduplicates() {
        let mut db = Database::open_in_memory().unwrap();
        for i in 0..25 {
            db.record_search_history(&format!("tag:{i}")).unwrap();
        }
        let items = db.list_search_history(50).unwrap();
        assert_eq!(items.len(), 20);
        db.delete_search_history_item(&items[0].query).unwrap();
        assert_eq!(db.list_search_history(50).unwrap().len(), 19);
        db.clear_search_history().unwrap();
        assert!(db.list_search_history(50).unwrap().is_empty());
    }

    #[test]
    fn smart_collections_roundtrip_crud() {
        let db = Database::open_in_memory().unwrap();
        let id = db
            .create_smart_collection("高分中文", "language:chinese rating:>=4")
            .unwrap();
        let list = db.list_smart_collections().unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].id, id);
        assert_eq!(list[0].query_text, "language:chinese rating:>=4");

        db.rename_smart_collection(id, "精選中文").unwrap();
        assert_eq!(db.list_smart_collections().unwrap()[0].name, "精選中文");

        db.delete_smart_collection(id).unwrap();
        assert!(db.list_smart_collections().unwrap().is_empty());
    }
}
