//! Per-book reader preferences and single-page bookmark persistence (dirty-checked).

use super::{Database, unix_now_secs};
use crate::error::DbError;
use crate::model::{BookBookmark, BookReaderPrefs, ReadingDirection, ViewMode};
use rusqlite::{OptionalExtension, params};

impl Database {
    // ── Per-Book Reader Preferences ──────────────────────────────────────────

    pub fn load_book_reader_prefs(&self, book_id: i64) -> Result<BookReaderPrefs, DbError> {
        let row = self
            .conn
            .query_row(
                "SELECT view_mode, reading_direction, double_page_offset,
                        double_page_single_cover, strip_width_px
                 FROM book_reader_prefs
                 WHERE book_id = ?1",
                params![book_id],
                |r| {
                    let vm: Option<String> = r.get(0)?;
                    let dir: Option<String> = r.get(1)?;
                    let offset: i64 = r.get(2)?;
                    let single_cover: Option<i64> = r.get(3)?;
                    let strip_w: Option<i64> = r.get(4)?;
                    Ok(BookReaderPrefs {
                        view_mode: vm.as_deref().map(ViewMode::from_str_db),
                        reading_direction: dir.as_deref().map(ReadingDirection::from_str_db),
                        double_page_offset: u8::from(offset != 0),
                        double_page_single_cover: single_cover.map(|v| v != 0),
                        strip_width_px: strip_w.map(|v| (v.clamp(600, 2400)) as u32),
                    })
                },
            )
            .optional()?;
        Ok(row.unwrap_or_default())
    }

    pub fn save_book_reader_prefs(
        &self,
        book_id: i64,
        prefs: &BookReaderPrefs,
    ) -> Result<(), DbError> {
        let existing = self.load_book_reader_prefs(book_id)?;
        if existing == *prefs {
            return Ok(());
        }
        if prefs.is_empty() {
            self.conn.execute(
                "DELETE FROM book_reader_prefs WHERE book_id = ?1",
                params![book_id],
            )?;
            return Ok(());
        }

        let vm = prefs.view_mode.map(ViewMode::as_str);
        let dir = prefs.reading_direction.map(ReadingDirection::as_str);
        let offset = i64::from(prefs.double_page_offset != 0);
        let single_cover = prefs.double_page_single_cover.map(i64::from);
        let strip_w = prefs.strip_width_px.map(|w| i64::from(w.clamp(600, 2400)));

        self.conn.execute(
            "INSERT INTO book_reader_prefs (
                book_id, view_mode, reading_direction, double_page_offset,
                double_page_single_cover, strip_width_px
             ) VALUES (?1, ?2, ?3, ?4, ?5, ?6)
             ON CONFLICT(book_id) DO UPDATE SET
                view_mode = excluded.view_mode,
                reading_direction = excluded.reading_direction,
                double_page_offset = excluded.double_page_offset,
                double_page_single_cover = excluded.double_page_single_cover,
                strip_width_px = excluded.strip_width_px",
            params![book_id, vm, dir, offset, single_cover, strip_w],
        )?;
        Ok(())
    }

    // ── Single-Page Bookmarks ────────────────────────────────────────────────

    pub fn list_book_bookmarks(&self, book_id: i64) -> Result<Vec<BookBookmark>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT book_id, page_index, note, created_at
             FROM book_bookmarks
             WHERE book_id = ?1
             ORDER BY page_index ASC",
        )?;
        let rows = stmt
            .query_map(params![book_id], |r| {
                Ok(BookBookmark {
                    book_id: r.get(0)?,
                    page_index: r.get::<_, i64>(1)?.max(0) as u32,
                    note: r.get(2)?,
                    created_at: r.get(3)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// Toggle a page bookmark on/off; returns `true` if now bookmarked, `false` if removed.
    pub fn toggle_book_bookmark(
        &self,
        book_id: i64,
        page_index: u32,
        note: &str,
    ) -> Result<bool, DbError> {
        let exists: bool = self
            .conn
            .query_row(
                "SELECT 1 FROM book_bookmarks WHERE book_id = ?1 AND page_index = ?2",
                params![book_id, i64::from(page_index)],
                |_| Ok(()),
            )
            .optional()?
            .is_some();

        if exists {
            self.conn.execute(
                "DELETE FROM book_bookmarks WHERE book_id = ?1 AND page_index = ?2",
                params![book_id, i64::from(page_index)],
            )?;
            return Ok(false);
        }

        self.conn.execute(
            "INSERT INTO book_bookmarks (book_id, page_index, note, created_at)
             VALUES (?1, ?2, ?3, ?4)",
            params![book_id, i64::from(page_index), note.trim(), unix_now_secs()],
        )?;
        Ok(true)
    }

    pub fn remove_book_bookmark(&self, book_id: i64, page_index: u32) -> Result<(), DbError> {
        self.conn.execute(
            "DELETE FROM book_bookmarks WHERE book_id = ?1 AND page_index = ?2",
            params![book_id, i64::from(page_index)],
        )?;
        Ok(())
    }
}
