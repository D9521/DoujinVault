//! Book read queries, library roots, virtualized grid projection, and unmatched lists.

use super::query::{SearchQuery, compile_order_by, compile_where};
use super::{
    BookThumbRow, Database, FileFingerprint, UnmatchedBookRow, clamp_sql_limit, unix_now_secs,
};
use crate::error::DbError;
use crate::model::{
    BookDetail, BookFormat, BookSummary, LibraryRoot, MetadataStatus, Tag, TagNamespace,
};
use rusqlite::{OptionalExtension, params, params_from_iter};
use std::collections::{HashMap, HashSet};

#[derive(Clone, Copy)]
enum UnmatchedFilter {
    PendingOnly,
    All,
    NotFoundOnly,
}

impl Database {
    // ── Library Roots ────────────────────────────────────────────────────────

    pub fn add_library_root(&self, path: &str) -> Result<i64, DbError> {
        let norm = path.trim().to_string();
        self.conn.execute(
            "INSERT OR IGNORE INTO library_roots (path, added_at) VALUES (?1, ?2)",
            params![norm, unix_now_secs()],
        )?;
        let id: i64 = self.conn.query_row(
            "SELECT id FROM library_roots WHERE path = ?1",
            params![norm],
            |r| r.get(0),
        )?;
        Ok(id)
    }

    pub fn remove_library_root(&self, id: i64) -> Result<(), DbError> {
        self.conn
            .execute("DELETE FROM library_roots WHERE id = ?1", params![id])?;
        Ok(())
    }

    pub fn list_library_roots(&self) -> Result<Vec<LibraryRoot>, DbError> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, path FROM library_roots ORDER BY id ASC")?;
        let rows = stmt
            .query_map([], |r| {
                Ok(LibraryRoot {
                    id: r.get(0)?,
                    path: r.get(1)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    // ── Incremental Scan & Thumbnail Queries ─────────────────────────────────

    pub fn file_fingerprints(&self) -> Result<HashMap<String, FileFingerprint>, DbError> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, file_path, mtime_secs, file_size FROM books")?;
        let mut map = HashMap::new();
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, String>(1)?,
                FileFingerprint {
                    id: r.get(0)?,
                    mtime_secs: r.get(2)?,
                    file_size: r.get::<_, i64>(3)?.max(0) as u64,
                },
            ))
        })?;
        for item in rows {
            let (path, fp) = item?;
            map.insert(path, fp);
        }
        Ok(map)
    }

    pub fn list_zip_books(&self) -> Result<Vec<(i64, String)>, DbError> {
        let mut stmt = self
            .conn
            .prepare("SELECT id, file_path FROM books WHERE file_format = 'zip'")?;
        let rows = stmt
            .query_map([], |r| Ok((r.get(0)?, r.get(1)?)))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn list_all_books_for_thumbs(&self) -> Result<Vec<BookThumbRow>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, file_path, COALESCE(cover_page_index, 0), cover_sha1, thumb_rel_path
             FROM books ORDER BY id ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(BookThumbRow {
                    id: r.get(0)?,
                    file_path: r.get(1)?,
                    cover_page_index: r.get::<_, i64>(2)?.max(0) as u32,
                    cover_sha1: r.get(3)?,
                    thumb_rel_path: r.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn list_referenced_thumb_rel_paths(&self) -> Result<HashSet<String>, DbError> {
        let mut stmt = self
            .conn
            .prepare("SELECT DISTINCT thumb_rel_path FROM books WHERE thumb_rel_path != ''")?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows.into_iter().map(|p| p.replace('\\', "/")).collect())
    }

    // ── Querying & Virtualized Grid Projection ───────────────────────────────

    pub fn query_books(
        &self,
        query: &SearchQuery,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<BookSummary>, usize), DbError> {
        let compiled = compile_where(query);
        let order_by = compile_order_by(query.sort, query.sort_dir);

        let count_sql = format!("SELECT COUNT(*) FROM books b WHERE {}", compiled.sql);
        let total: i64 =
            self.conn
                .query_row(&count_sql, params_from_iter(compiled.params.iter()), |r| {
                    r.get(0)
                })?;

        let data_sql = format!(
            "SELECT b.id, b.raw_filename, b.title, b.title_jp, b.file_format, b.page_count,
                    b.language_badge, b.thumb_rel_path, b.rating, b.last_read_page,
                    EXISTS(SELECT 1 FROM collection_books cb WHERE cb.book_id = b.id) AS is_fav
             FROM books b
             WHERE {}
             ORDER BY {}
             LIMIT ? OFFSET ?",
            compiled.sql, order_by
        );

        let mut full_params = compiled.params;
        full_params.push(rusqlite::types::Value::Integer(clamp_sql_limit(limit)));
        full_params.push(rusqlite::types::Value::Integer(
            i64::try_from(offset).unwrap_or(i64::MAX),
        ));

        let mut stmt = self.conn.prepare(&data_sql)?;
        let items = stmt
            .query_map(params_from_iter(full_params.iter()), map_book_summary_row)?
            .collect::<Result<Vec<_>, _>>()?;

        Ok((items, total.max(0) as usize))
    }

    pub fn get_book_detail(&self, book_id: i64) -> Result<BookDetail, DbError> {
        let mut detail = self
            .conn
            .query_row(
                "SELECT id, file_path, file_format, file_size, raw_filename, title, title_jp,
                        page_count, COALESCE(cover_page_index, 0), cover_sha1, thumb_rel_path,
                        language_badge, rating, last_read_page, last_read_at, metadata_status,
                        COALESCE(nh_not_found, 0), source_url, imported_at
                 FROM books WHERE id = ?1",
                params![book_id],
                map_book_detail_row,
            )
            .optional()?
            .ok_or_else(|| DbError::NotFound(format!("book id {book_id}")))?;

        let mut tag_stmt = self.conn.prepare(
            "SELECT t.id, t.namespace, t.name, t.name_zh,
                    (SELECT COUNT(*) FROM book_tags bt2 WHERE bt2.tag_id = t.id) AS cnt
             FROM tags t
             JOIN book_tags bt ON bt.tag_id = t.id
             WHERE bt.book_id = ?1
             ORDER BY t.namespace ASC, cnt DESC, t.name ASC",
        )?;
        detail.tags = tag_stmt
            .query_map(params![book_id], |r| {
                let ns_str: String = r.get(1)?;
                Ok(Tag {
                    id: r.get(0)?,
                    namespace: TagNamespace::from_str_loose(&ns_str).unwrap_or(TagNamespace::Other),
                    name: r.get(2)?,
                    name_zh: r.get(3)?,
                    book_count: r.get(4)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut col_stmt = self
            .conn
            .prepare("SELECT collection_id FROM collection_books WHERE book_id = ?1")?;
        detail.collection_ids = col_stmt
            .query_map(params![book_id], |r| r.get(0))?
            .collect::<Result<Vec<_>, _>>()?;

        Ok(detail)
    }

    pub fn get_random_book_id(&self) -> Result<Option<i64>, DbError> {
        let count: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM books", [], |r| r.get(0))?;
        if count <= 0 {
            return Ok(None);
        }
        self.conn
            .query_row(
                "SELECT id FROM books LIMIT 1 OFFSET (abs(random()) % ?1)",
                params![count],
                |r| r.get(0),
            )
            .optional()
            .map_err(DbError::from)
    }

    /// Pick a random book within the active search/scope filter (`#9`).
    pub fn get_random_book_id_for_query(
        &self,
        query: &SearchQuery,
    ) -> Result<Option<i64>, DbError> {
        let compiled = compile_where(query);
        let count_sql = format!("SELECT COUNT(*) FROM books b WHERE {}", compiled.sql);
        let count: i64 =
            self.conn
                .query_row(&count_sql, params_from_iter(compiled.params.iter()), |r| {
                    r.get(0)
                })?;
        if count <= 0 {
            return Ok(None);
        }
        let pick_sql = format!(
            "SELECT b.id FROM books b WHERE {} LIMIT 1 OFFSET (abs(random()) % ?)",
            compiled.sql
        );
        let mut full_params = compiled.params;
        full_params.push(rusqlite::types::Value::Integer(count));
        self.conn
            .query_row(&pick_sql, params_from_iter(full_params.iter()), |r| {
                r.get(0)
            })
            .optional()
            .map_err(DbError::from)
    }

    /// List related books sharing artist, group, or parody tags with `book_id` (`#13`).
    pub fn list_related_books(
        &self,
        book_id: i64,
        limit: usize,
    ) -> Result<Vec<BookSummary>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT b.id, b.raw_filename, b.title, b.title_jp, b.file_format, b.page_count,
                    b.language_badge, b.thumb_rel_path, b.rating, b.last_read_page,
                    EXISTS(SELECT 1 FROM collection_books cb WHERE cb.book_id = b.id) AS is_fav,
                    SUM(CASE t.namespace
                        WHEN 'artist' THEN 5
                        WHEN 'group' THEN 4
                        WHEN 'parody' THEN 3
                        ELSE 1
                    END) AS rel_score
             FROM books b
             JOIN book_tags bt ON bt.book_id = b.id
             JOIN tags t ON t.id = bt.tag_id
             WHERE b.id != ?1
               AND t.namespace IN ('artist', 'group', 'parody')
               AND bt.tag_id IN (SELECT tag_id FROM book_tags WHERE book_id = ?1)
             GROUP BY b.id
             ORDER BY rel_score DESC, b.rating DESC, b.imported_at DESC
             LIMIT ?2",
        )?;
        let rows = stmt
            .query_map(
                params![book_id, clamp_sql_limit(limit)],
                map_book_summary_row,
            )?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    /// List specific books by ID formatted as `UnmatchedBookRow` for targeted/selected online match.
    pub fn list_books_for_batch_match_by_ids(
        &self,
        book_ids: &[i64],
    ) -> Result<Vec<UnmatchedBookRow>, DbError> {
        if book_ids.is_empty() {
            return Ok(Vec::new());
        }
        let placeholders = vec!["?"; book_ids.len()].join(",");
        let books_sql = format!(
            "SELECT id, file_path, thumb_rel_path, raw_filename, title, title_norm, page_count, cover_sha1, language_badge
             FROM books
             WHERE id IN ({placeholders})
             ORDER BY id ASC"
        );
        let id_params: Vec<rusqlite::types::Value> = book_ids
            .iter()
            .map(|&id| rusqlite::types::Value::Integer(id))
            .collect();
        let mut stmt = self.conn.prepare(&books_sql)?;
        let mut rows = stmt
            .query_map(params_from_iter(id_params.iter()), |r| {
                Ok(UnmatchedBookRow {
                    id: r.get(0)?,
                    file_path: r.get(1)?,
                    thumb_rel_path: r.get(2)?,
                    raw_filename: r.get(3)?,
                    title: r.get(4)?,
                    title_norm: r.get(5)?,
                    page_count: r.get::<_, i64>(6)?.max(0) as u32,
                    cover_sha1: r.get(7)?,
                    language_badge: r.get(8)?,
                    artists: Vec::new(),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        if rows.is_empty() {
            return Ok(rows);
        }

        let artists_sql = format!(
            "SELECT bt.book_id, t.name
             FROM book_tags bt
             JOIN tags t ON t.id = bt.tag_id
             WHERE bt.book_id IN ({placeholders})
               AND t.namespace IN ('artist', 'group')"
        );
        let mut artist_stmt = self.conn.prepare(&artists_sql)?;
        let mut by_book: HashMap<i64, Vec<String>> = HashMap::new();
        let artist_rows = artist_stmt.query_map(params_from_iter(id_params.iter()), |r| {
            Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?))
        })?;
        for pair in artist_rows {
            let (bid, name) = pair?;
            by_book.entry(bid).or_default().push(name);
        }
        for row in &mut rows {
            if let Some(artists) = by_book.remove(&row.id) {
                row.artists = artists;
            }
        }
        Ok(rows)
    }

    /// List unmatched/tier0 books eligible for online batch matching (excludes `nh_not_found = 1`).
    pub fn list_unmatched_books(&self) -> Result<Vec<UnmatchedBookRow>, DbError> {
        self.list_unmatched_by_filter(UnmatchedFilter::PendingOnly)
    }

    /// List all unmatched/tier0 books including those previously marked `nh_not_found = 1`.
    pub fn list_unmatched_books_including_not_found(
        &self,
    ) -> Result<Vec<UnmatchedBookRow>, DbError> {
        self.list_unmatched_by_filter(UnmatchedFilter::All)
    }

    /// List books previously marked `nh_not_found = 1` that are still unmatched/tier0.
    pub fn list_nh_not_found_books(&self) -> Result<Vec<UnmatchedBookRow>, DbError> {
        self.list_unmatched_by_filter(UnmatchedFilter::NotFoundOnly)
    }

    fn list_unmatched_by_filter(
        &self,
        filter: UnmatchedFilter,
    ) -> Result<Vec<UnmatchedBookRow>, DbError> {
        let extra_where = match filter {
            UnmatchedFilter::PendingOnly => "AND COALESCE(nh_not_found, 0) = 0",
            UnmatchedFilter::All => "",
            UnmatchedFilter::NotFoundOnly => "AND COALESCE(nh_not_found, 0) = 1",
        };
        let books_sql = format!(
            "SELECT id, file_path, thumb_rel_path, raw_filename, title, title_norm, page_count, cover_sha1, language_badge
             FROM books
             WHERE metadata_status IN ('unmatched', 'tier0') {extra_where}
             ORDER BY id ASC"
        );
        let mut stmt = self.conn.prepare(&books_sql)?;
        let mut rows = stmt
            .query_map([], |r| {
                Ok(UnmatchedBookRow {
                    id: r.get(0)?,
                    file_path: r.get(1)?,
                    thumb_rel_path: r.get(2)?,
                    raw_filename: r.get(3)?,
                    title: r.get(4)?,
                    title_norm: r.get(5)?,
                    page_count: r.get::<_, i64>(6)?.max(0) as u32,
                    cover_sha1: r.get(7)?,
                    language_badge: r.get(8)?,
                    artists: Vec::new(),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        if rows.is_empty() {
            return Ok(rows);
        }

        // Batch-load all artist/group tags for unmatched books in 1 query (eliminates N+1).
        let artists_sql = format!(
            "SELECT bt.book_id, t.name
             FROM book_tags bt
             JOIN tags t ON t.id = bt.tag_id
             JOIN books b ON b.id = bt.book_id
             WHERE b.metadata_status IN ('unmatched', 'tier0') {extra_where}
               AND t.namespace IN ('artist', 'group')"
        );
        let mut artist_stmt = self.conn.prepare(&artists_sql)?;
        let mut by_book: HashMap<i64, Vec<String>> = HashMap::new();
        let artist_rows =
            artist_stmt.query_map([], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?)))?;
        for pair in artist_rows {
            let (bid, name) = pair?;
            by_book.entry(bid).or_default().push(name);
        }
        for row in &mut rows {
            if let Some(artists) = by_book.remove(&row.id) {
                row.artists = artists;
            }
        }
        Ok(rows)
    }
}

pub(super) fn map_book_summary_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<BookSummary> {
    let fmt_str: String = r.get(4)?;
    Ok(BookSummary {
        id: r.get(0)?,
        raw_filename: r.get(1)?,
        title: r.get(2)?,
        title_jp: r.get(3)?,
        file_format: BookFormat::from_str_db(&fmt_str).unwrap_or(BookFormat::Cbz),
        page_count: r.get::<_, i64>(5)?.max(0) as u32,
        language_badge: r.get(6)?,
        thumb_rel_path: r.get(7)?,
        rating: r.get::<_, i64>(8)?.clamp(0, 5) as u8,
        last_read_page: r.get::<_, i64>(9)?.max(0) as u32,
        is_favorited: r.get::<_, i64>(10)? != 0,
    })
}

fn map_book_detail_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<BookDetail> {
    let fmt_str: String = r.get(2)?;
    let status_str: String = r.get(15)?;
    Ok(BookDetail {
        id: r.get(0)?,
        file_path: r.get(1)?,
        file_format: BookFormat::from_str_db(&fmt_str).unwrap_or(BookFormat::Cbz),
        file_size: r.get::<_, i64>(3)?.max(0) as u64,
        raw_filename: r.get(4)?,
        title: r.get(5)?,
        title_jp: r.get(6)?,
        page_count: r.get::<_, i64>(7)?.max(0) as u32,
        cover_page_index: r.get::<_, i64>(8)?.max(0) as u32,
        cover_sha1: r.get(9)?,
        thumb_rel_path: r.get(10)?,
        language_badge: r.get(11)?,
        rating: r.get::<_, i64>(12)?.clamp(0, 5) as u8,
        last_read_page: r.get::<_, i64>(13)?.max(0) as u32,
        last_read_at: r.get(14)?,
        metadata_status: MetadataStatus::from_str_db(&status_str),
        nh_not_found: r.get::<_, i64>(16)? != 0,
        source_url: r.get(17)?,
        imported_at: r.get(18)?,
        tags: Vec::new(),
        collection_ids: Vec::new(),
    })
}
