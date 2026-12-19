//! SQLite persistence layer (WAL, FTS5 trigram, reverse covering tag index).

pub mod query;

use crate::error::DbError;
use crate::model::{
    AppSettings, BatchIntervalPreset, BookDetail, BookFormat, BookSummary, CardDensity, Collection,
    CoverFit, CustomMetadataSource, EdgeSensitivity, LibraryRoot, LibraryStats, MetadataStatus,
    ProxyMode, ReaderResizeFilter, ReaderSharpenLevel, ReadingDirection, RendererBackend,
    SortOrder, Tag, TagInput, TagNamespace, TaxonomyCategory, TaxonomySort, ThumbQualityPreset,
    TitleDisplayMode, ViewMode,
};
use query::{SearchQuery, compile_order_by, compile_where, escape_like};
use rusqlite::{Connection, OptionalExtension, params, params_from_iter};
use std::collections::{HashMap, HashSet};
use std::path::Path;
use std::time::{SystemTime, UNIX_EPOCH};

const SCHEMA_SQL: &str = include_str!("schema.sql");
pub const DEFAULT_FAVORITES_COLLECTION: &str = "我的最愛";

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
    conn: Connection,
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
        // Forward-compatible migration for existing databases created prior to nh_not_found.
        let _ = conn.execute(
            "ALTER TABLE books ADD COLUMN nh_not_found INTEGER NOT NULL DEFAULT 0",
            [],
        );

        let db = Self { conn };
        db.ensure_default_favorites_collection()?;
        Ok(db)
    }

    fn ensure_default_favorites_collection(&self) -> Result<i64, DbError> {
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

    /// Populate `count` deterministic synthetic books + tags for release benchmarking.
    pub fn seed_benchmark_library(&self, count: usize) -> Result<(), DbError> {
        let conn = &self.conn;
        conn.execute_batch("BEGIN IMMEDIATE;")?;
        {
            let mut ins_tag = conn.prepare(
                "INSERT OR IGNORE INTO tags (namespace, name, name_zh) VALUES (?1, ?2, ?3)",
            )?;
            for i in 0..30 {
                ins_tag.execute(params!["artist", format!("artist_{i:03}"), ""])?;
            }
            for (en, zh) in [
                ("glasses", "眼鏡"),
                ("stockings", "絲襪"),
                ("schoolgirl uniform", "水手服"),
                ("maid", "女僕"),
                ("ponytail", "馬尾"),
                ("sole female", "單女"),
                ("swimsuit", "泳裝"),
                ("kimono", "和服"),
                ("catgirl", "貓娘"),
                ("elf", "精靈"),
            ] {
                ins_tag.execute(params!["female", en, zh])?;
            }
            ins_tag.execute(params!["male", "yaoi", "耽美"])?;
            ins_tag.execute(params!["language", "chinese", "中文"])?;
            ins_tag.execute(params!["language", "japanese", "日文"])?;

            let mut ins_book = conn.prepare(
                "INSERT INTO books (
                    file_path, file_format, file_size, mtime_secs, raw_filename,
                    title, title_jp, title_norm, page_count, cover_sha1,
                    thumb_rel_path, language_badge, rating, metadata_status, imported_at, updated_at
                 ) VALUES (?1, 'cbz', 10485760, 1700000000, ?2, ?3, '', ?4, ?5, '', '', '中', ?6, 'tier1', ?7, ?7)",
            )?;
            let mut ins_link =
                conn.prepare("INSERT OR IGNORE INTO book_tags (book_id, tag_id) VALUES (?1, ?2)")?;

            for idx in 1..=(count as i64) {
                let title = if idx % 200 == 0 {
                    format!("純愛夏日時光 Vol.{idx}")
                } else {
                    format!("Doujin Archive Volume #{idx:05}")
                };
                ins_book.execute(params![
                    format!(r"D:\Books\book_{idx:05}.cbz"),
                    format!("book_{idx:05}.cbz"),
                    title,
                    format!("doujinarchivevolume{idx}"),
                    20 + (idx % 80),
                    idx % 6,
                    1_700_000_000 + idx
                ])?;
                ins_link.execute(params![idx, 1 + (idx % 30)])?;
                ins_link.execute(params![idx, 31 + (idx % 10)])?;
                ins_link.execute(params![idx, if idx % 2 == 0 { 42 } else { 43 }])?;
                if idx % 7 == 0 {
                    ins_link.execute(params![idx, 41i64])?;
                }
            }
        }
        conn.execute_batch("COMMIT;")?;
        Ok(())
    }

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

    // ── Books & Incremental Scan Support ─────────────────────────────────────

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

    pub fn upsert_book(&mut self, rec: &NewBookRecord) -> Result<i64, DbError> {
        let tx = self.conn.transaction()?;
        let now = unix_now_secs();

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
                    rec.file_size as i64,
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
                    rec.file_size as i64,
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
            attach_tags_tx(&tx, book_id, &rec.tags)?;
        }

        tx.commit()?;
        Ok(book_id)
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
        let mut stmt = self
            .conn
            .prepare("SELECT id, file_path, cover_sha1, thumb_rel_path FROM books ORDER BY id ASC")?;
        let rows = stmt
            .query_map([], |r| {
                Ok(BookThumbRow {
                    id: r.get(0)?,
                    file_path: r.get(1)?,
                    cover_sha1: r.get(2)?,
                    thumb_rel_path: r.get(3)?,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn update_book_thumb_info(
        &self,
        book_id: i64,
        cover_sha1: &str,
        thumb_rel_path: &str,
    ) -> Result<(), DbError> {
        self.conn.execute(
            "UPDATE books SET cover_sha1 = ?1, thumb_rel_path = ?2, updated_at = ?3 WHERE id = ?4",
            params![cover_sha1, thumb_rel_path, unix_now_secs(), book_id],
        )?;
        Ok(())
    }

    pub fn list_referenced_thumb_rel_paths(&self) -> Result<HashSet<String>, DbError> {
        let mut stmt = self
            .conn
            .prepare("SELECT DISTINCT thumb_rel_path FROM books WHERE thumb_rel_path != ''")?;
        let rows = stmt
            .query_map([], |r| r.get::<_, String>(0))?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows
            .into_iter()
            .map(|p| p.replace('\\', "/"))
            .collect())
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

    // ── Querying & Virtualized Grid Projection ───────────────────────────────

    pub fn query_books(
        &self,
        query: &SearchQuery,
        limit: usize,
        offset: usize,
    ) -> Result<(Vec<BookSummary>, usize), DbError> {
        let compiled = compile_where(query);
        let order_by = compile_order_by(query.sort);

        let count_sql = format!("SELECT COUNT(*) FROM books b WHERE {}", compiled.sql);
        let total: i64 =
            self.conn
                .query_row(&count_sql, params_from_iter(compiled.params.iter()), |r| {
                    r.get(0)
                })?;

        let data_sql = format!(
            "SELECT b.id, b.title, b.title_jp, b.file_format, b.page_count, b.language_badge,
                    b.thumb_rel_path, b.rating, b.last_read_page,
                    EXISTS(SELECT 1 FROM collection_books cb WHERE cb.book_id = b.id) AS is_fav
             FROM books b
             WHERE {}
             ORDER BY {}
             LIMIT ? OFFSET ?",
            compiled.sql, order_by
        );

        let mut full_params = compiled.params;
        full_params.push(rusqlite::types::Value::Integer(limit as i64));
        full_params.push(rusqlite::types::Value::Integer(offset as i64));

        let mut stmt = self.conn.prepare(&data_sql)?;
        let items = stmt
            .query_map(params_from_iter(full_params.iter()), |r| {
                let fmt_str: String = r.get(3)?;
                Ok(BookSummary {
                    id: r.get(0)?,
                    title: r.get(1)?,
                    title_jp: r.get(2)?,
                    file_format: BookFormat::from_extension(&fmt_str).unwrap_or(BookFormat::Cbz),
                    page_count: r.get::<_, i64>(4)?.max(0) as u32,
                    language_badge: r.get(5)?,
                    thumb_rel_path: r.get(6)?,
                    rating: r.get::<_, i64>(7)?.clamp(0, 5) as u8,
                    last_read_page: r.get::<_, i64>(8)?.max(0) as u32,
                    is_favorited: r.get::<_, i64>(9)? != 0,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        Ok((items, total.max(0) as usize))
    }

    pub fn get_book_detail(&self, book_id: i64) -> Result<BookDetail, DbError> {
        let mut detail = self
            .conn
            .query_row(
                "SELECT id, file_path, file_format, file_size, raw_filename, title, title_jp,
                        page_count, cover_sha1, thumb_rel_path, language_badge, rating, last_read_page,
                        last_read_at, metadata_status, COALESCE(nh_not_found, 0), source_url, imported_at
                 FROM books WHERE id = ?1",
                params![book_id],
                |r| {
                    let fmt_str: String = r.get(2)?;
                    let status_str: String = r.get(14)?;
                    Ok(BookDetail {
                        id: r.get(0)?,
                        file_path: r.get(1)?,
                        file_format: BookFormat::from_extension(&fmt_str)
                            .unwrap_or(BookFormat::Cbz),
                        file_size: r.get::<_, i64>(3)?.max(0) as u64,
                        raw_filename: r.get(4)?,
                        title: r.get(5)?,
                        title_jp: r.get(6)?,
                        page_count: r.get::<_, i64>(7)?.max(0) as u32,
                        cover_sha1: r.get(8)?,
                        thumb_rel_path: r.get(9)?,
                        language_badge: r.get(10)?,
                        rating: r.get::<_, i64>(11)?.clamp(0, 5) as u8,
                        last_read_page: r.get::<_, i64>(12)?.max(0) as u32,
                        last_read_at: r.get(13)?,
                        metadata_status: MetadataStatus::from_str_db(&status_str),
                        nh_not_found: r.get::<_, i64>(15)? != 0,
                        source_url: r.get(16)?,
                        imported_at: r.get(17)?,
                        tags: Vec::new(),
                        collection_ids: Vec::new(),
                    })
                },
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

    pub fn set_book_rating(&self, book_id: i64, rating: u8) -> Result<(), DbError> {
        self.conn.execute(
            "UPDATE books SET rating = ?1, updated_at = ?2 WHERE id = ?3",
            params![rating.min(5) as i64, unix_now_secs(), book_id],
        )?;
        Ok(())
    }

    pub fn update_read_progress(&self, book_id: i64, page: u32) -> Result<(), DbError> {
        let now = unix_now_secs();
        self.conn.execute(
            "UPDATE books SET last_read_page = ?1, last_read_at = ?2, updated_at = ?2 WHERE id = ?3",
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
        let now = unix_now_secs();

        if let Some(t) = title {
            tx.execute(
                "UPDATE books SET title = ?1, updated_at = ?2 WHERE id = ?3",
                params![t, now, book_id],
            )?;
        }
        if let Some(tjp) = title_jp {
            tx.execute(
                "UPDATE books SET title_jp = ?1, updated_at = ?2 WHERE id = ?3",
                params![tjp, now, book_id],
            )?;
        }
        if let Some(tn) = title_norm {
            tx.execute(
                "UPDATE books SET title_norm = ?1, updated_at = ?2 WHERE id = ?3",
                params![tn, now, book_id],
            )?;
        }
        if let Some(lang) = language_badge {
            tx.execute(
                "UPDATE books SET language_badge = ?1, updated_at = ?2 WHERE id = ?3",
                params![lang, now, book_id],
            )?;
        }
        if let Some(url) = source_url {
            tx.execute(
                "UPDATE books SET source_url = ?1, updated_at = ?2 WHERE id = ?3",
                params![url, now, book_id],
            )?;
        }
        tx.execute(
            "UPDATE books SET metadata_status = ?1, nh_not_found = 0, updated_at = ?2 WHERE id = ?3",
            params![status.as_str(), now, book_id],
        )?;

        if replace_existing_tags {
            tx.execute("DELETE FROM book_tags WHERE book_id = ?1", params![book_id])?;
        }
        if !tags.is_empty() {
            attach_tags_tx(&tx, book_id, tags)?;
        }

        tx.commit()?;
        Ok(())
    }

    pub fn mark_book_nh_not_found(&self, book_id: i64, not_found: bool) -> Result<(), DbError> {
        self.conn.execute(
            "UPDATE books SET nh_not_found = ?1, updated_at = ?2 WHERE id = ?3",
            params![i64::from(not_found), unix_now_secs(), book_id],
        )?;
        Ok(())
    }

    pub fn get_random_book_id(&self) -> Result<Option<i64>, DbError> {
        self.conn
            .query_row("SELECT id FROM books ORDER BY RANDOM() LIMIT 1", [], |r| {
                r.get(0)
            })
            .optional()
            .map_err(DbError::from)
    }

    pub fn list_taxonomy_tags(
        &self,
        category: TaxonomyCategory,
        filter: &str,
        sort: TaxonomySort,
        limit: usize,
    ) -> Result<Vec<Tag>, DbError> {
        let ns_clause = match category {
            TaxonomyCategory::Tags => "t.namespace IN ('female','male','mixed','other')",
            TaxonomyCategory::Artists => "t.namespace = 'artist'",
            TaxonomyCategory::Groups => "t.namespace = 'group'",
            TaxonomyCategory::Parodies => "t.namespace = 'parody'",
            TaxonomyCategory::Characters => "t.namespace = 'character'",
            TaxonomyCategory::Languages => "t.namespace = 'language'",
            TaxonomyCategory::Categories => "t.namespace = 'category'",
        };
        let order_clause = match sort {
            TaxonomySort::Popular => "cnt DESC, t.name ASC",
            TaxonomySort::Alpha => "t.name COLLATE NOCASE ASC, cnt DESC",
        };
        let trimmed = filter.trim().to_ascii_lowercase();
        let sql = if trimmed.is_empty() {
            format!(
                "SELECT t.id, t.namespace, t.name, t.name_zh, COUNT(bt.book_id) AS cnt
                 FROM tags t
                 JOIN book_tags bt ON bt.tag_id = t.id
                 WHERE {ns_clause}
                 GROUP BY t.id
                 ORDER BY {order_clause}
                 LIMIT ?1"
            )
        } else {
            format!(
                "SELECT t.id, t.namespace, t.name, t.name_zh, COUNT(bt.book_id) AS cnt
                 FROM tags t
                 JOIN book_tags bt ON bt.tag_id = t.id
                 WHERE {ns_clause}
                   AND (t.name LIKE ?1 ESCAPE '\\' OR t.name_zh LIKE ?1 ESCAPE '\\')
                 GROUP BY t.id
                 ORDER BY {order_clause}
                 LIMIT ?2"
            )
        };

        let mut stmt = self.conn.prepare(&sql)?;
        let rows = if trimmed.is_empty() {
            stmt.query_map(params![limit as i64], map_tag_row)?
                .collect::<Result<Vec<_>, _>>()?
        } else {
            let like = format!("%{}%", escape_like(&trimmed));
            stmt.query_map(params![like, limit as i64], map_tag_row)?
                .collect::<Result<Vec<_>, _>>()?
        };
        Ok(rows)
    }

    // ── Custom Third-Party Metadata Sources ──────────────────────────────────

    pub fn list_custom_meta_sources(&self) -> Result<Vec<CustomMetadataSource>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, search_url_template, api_key, enabled
             FROM custom_meta_sources
             ORDER BY id ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(CustomMetadataSource {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    search_url_template: r.get(2)?,
                    api_key: r.get(3)?,
                    enabled: r.get::<_, i64>(4)? != 0,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn add_custom_meta_source(
        &self,
        name: &str,
        search_url_template: &str,
        api_key: &str,
    ) -> Result<i64, DbError> {
        let clean_name = name.trim();
        let clean_url = search_url_template.trim();
        if clean_name.is_empty() || clean_url.is_empty() {
            return Err(DbError::InvalidQuery(
                "來源名稱與 API 搜尋模板網址不可為空".to_string(),
            ));
        }
        if !clean_url.starts_with("http://") && !clean_url.starts_with("https://") {
            return Err(DbError::InvalidQuery(
                "API 網址必須以 http:// 或 https:// 開頭".to_string(),
            ));
        }
        self.conn.execute(
            "INSERT INTO custom_meta_sources (name, search_url_template, api_key, enabled, created_at)
             VALUES (?1, ?2, ?3, 1, ?4)
             ON CONFLICT(name) DO UPDATE SET
                search_url_template = excluded.search_url_template,
                api_key = excluded.api_key,
                enabled = 1",
            params![clean_name, clean_url, api_key.trim(), unix_now_secs()],
        )?;
        let id: i64 = self.conn.query_row(
            "SELECT id FROM custom_meta_sources WHERE name = ?1",
            params![clean_name],
            |r| r.get(0),
        )?;
        Ok(id)
    }

    pub fn delete_custom_meta_source(&self, id: i64) -> Result<(), DbError> {
        self.conn.execute(
            "DELETE FROM custom_meta_sources WHERE id = ?1",
            params![id],
        )?;
        Ok(())
    }

    /// List unmatched/tier0 books eligible for online batch matching
    /// (excludes books already marked `nh_not_found = 1` to avoid repeated queries).
    pub fn list_unmatched_books(&self) -> Result<Vec<UnmatchedBookRow>, DbError> {
        self.list_unmatched_books_filtered(true)
    }

    /// List all unmatched/tier0 books including those previously marked `nh_not_found = 1`
    /// (used by offline E-Hentai `api_dump.sqlite` matching).
    pub fn list_unmatched_books_including_not_found(&self) -> Result<Vec<UnmatchedBookRow>, DbError> {
        self.list_unmatched_books_filtered(false)
    }

    /// List books previously marked `nh_not_found = 1` that are still unmatched/tier0
    /// (used for one-click E-Hentai fallback batch matching).
    pub fn list_nh_not_found_books(&self) -> Result<Vec<UnmatchedBookRow>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, raw_filename, title, title_norm, page_count, cover_sha1, language_badge
             FROM books
             WHERE metadata_status IN ('unmatched', 'tier0')
               AND COALESCE(nh_not_found, 0) = 1
             ORDER BY id ASC",
        )?;
        let mut rows = stmt
            .query_map([], |r| {
                Ok(UnmatchedBookRow {
                    id: r.get(0)?,
                    raw_filename: r.get(1)?,
                    title: r.get(2)?,
                    title_norm: r.get(3)?,
                    page_count: r.get::<_, i64>(4)?.max(0) as u32,
                    cover_sha1: r.get(5)?,
                    language_badge: r.get(6)?,
                    artists: Vec::new(),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut artist_stmt = self.conn.prepare(
            "SELECT t.name FROM tags t
             JOIN book_tags bt ON bt.tag_id = t.id
             WHERE bt.book_id = ?1 AND t.namespace IN ('artist', 'group')",
        )?;
        for row in &mut rows {
            row.artists = artist_stmt
                .query_map(params![row.id], |r| r.get(0))?
                .collect::<Result<Vec<String>, _>>()?;
        }
        Ok(rows)
    }

    fn list_unmatched_books_filtered(
        &self,
        exclude_nh_not_found: bool,
    ) -> Result<Vec<UnmatchedBookRow>, DbError> {
        let sql = if exclude_nh_not_found {
            "SELECT id, raw_filename, title, title_norm, page_count, cover_sha1, language_badge
             FROM books
             WHERE metadata_status IN ('unmatched', 'tier0')
               AND COALESCE(nh_not_found, 0) = 0
             ORDER BY id ASC"
        } else {
            "SELECT id, raw_filename, title, title_norm, page_count, cover_sha1, language_badge
             FROM books
             WHERE metadata_status IN ('unmatched', 'tier0')
             ORDER BY id ASC"
        };
        let mut stmt = self.conn.prepare(sql)?;
        let mut rows = stmt
            .query_map([], |r| {
                Ok(UnmatchedBookRow {
                    id: r.get(0)?,
                    raw_filename: r.get(1)?,
                    title: r.get(2)?,
                    title_norm: r.get(3)?,
                    page_count: r.get::<_, i64>(4)?.max(0) as u32,
                    cover_sha1: r.get(5)?,
                    language_badge: r.get(6)?,
                    artists: Vec::new(),
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;

        let mut artist_stmt = self.conn.prepare(
            "SELECT t.name FROM tags t
             JOIN book_tags bt ON bt.tag_id = t.id
             WHERE bt.book_id = ?1 AND t.namespace IN ('artist', 'group')",
        )?;
        for row in &mut rows {
            row.artists = artist_stmt
                .query_map(params![row.id], |r| r.get(0))?
                .collect::<Result<Vec<String>, _>>()?;
        }
        Ok(rows)
    }

    // ── Tags & Autocomplete & Translation ────────────────────────────────────

    pub fn autocomplete_tags(&self, prefix: &str, limit: usize) -> Result<Vec<Tag>, DbError> {
        let trimmed = prefix.trim();
        let (ns_filter, term) = if let Some((ns, rest)) = trimmed.split_once(':') {
            (TagNamespace::from_str_loose(ns), rest.trim())
        } else {
            (None, trimmed)
        };

        let like = format!("%{}%", escape_like(&term.to_ascii_lowercase()));
        let mut results = Vec::new();

        if let Some(ns) = ns_filter {
            let mut stmt = self.conn.prepare(
                "SELECT t.id, t.namespace, t.name, t.name_zh, COUNT(bt.book_id) AS cnt
                 FROM tags t
                 LEFT JOIN book_tags bt ON bt.tag_id = t.id
                 WHERE t.namespace = ?1
                   AND (t.name LIKE ?2 ESCAPE '\\' OR t.name_zh LIKE ?2 ESCAPE '\\')
                 GROUP BY t.id
                 ORDER BY cnt DESC, t.name ASC
                 LIMIT ?3",
            )?;
            let rows = stmt.query_map(params![ns.as_str(), like, limit as i64], map_tag_row)?;
            for r in rows {
                results.push(r?);
            }
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT t.id, t.namespace, t.name, t.name_zh, COUNT(bt.book_id) AS cnt
                 FROM tags t
                 LEFT JOIN book_tags bt ON bt.tag_id = t.id
                 WHERE t.name LIKE ?1 ESCAPE '\\' OR t.name_zh LIKE ?1 ESCAPE '\\'
                 GROUP BY t.id
                 ORDER BY cnt DESC, t.name ASC
                 LIMIT ?2",
            )?;
            let rows = stmt.query_map(params![like, limit as i64], map_tag_row)?;
            for r in rows {
                results.push(r?);
            }
        }
        Ok(results)
    }

    pub fn list_popular_tags(
        &self,
        namespace: Option<TagNamespace>,
        limit: usize,
    ) -> Result<Vec<Tag>, DbError> {
        if let Some(ns) = namespace {
            let mut stmt = self.conn.prepare(
                "SELECT t.id, t.namespace, t.name, t.name_zh, COUNT(bt.book_id) AS cnt
                 FROM tags t
                 JOIN book_tags bt ON bt.tag_id = t.id
                 WHERE t.namespace = ?1
                 GROUP BY t.id
                 ORDER BY cnt DESC, t.name ASC
                 LIMIT ?2",
            )?;
            let rows = stmt
                .query_map(params![ns.as_str(), limit as i64], map_tag_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        } else {
            let mut stmt = self.conn.prepare(
                "SELECT t.id, t.namespace, t.name, t.name_zh, COUNT(bt.book_id) AS cnt
                 FROM tags t
                 JOIN book_tags bt ON bt.tag_id = t.id
                 GROUP BY t.id
                 ORDER BY cnt DESC, t.name ASC
                 LIMIT ?1",
            )?;
            let rows = stmt
                .query_map(params![limit as i64], map_tag_row)?
                .collect::<Result<Vec<_>, _>>()?;
            Ok(rows)
        }
    }

    pub fn apply_tag_translations(
        &mut self,
        dict: &HashMap<(TagNamespace, String), String>,
    ) -> Result<usize, DbError> {
        let tx = self.conn.transaction()?;
        let mut updated = 0usize;
        {
            let mut stmt = tx.prepare(
                "UPDATE tags SET name_zh = ?1 WHERE namespace = ?2 AND name = ?3 AND name_zh != ?1",
            )?;
            for ((ns, name), zh) in dict {
                updated += stmt.execute(params![zh, ns.as_str(), name])?;
            }
        }
        tx.commit()?;
        Ok(updated)
    }

    // ── Collections ──────────────────────────────────────────────────────────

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
            "UPDATE collections SET name = ?1 WHERE id = ?2",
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

    // ── Stats & Settings ─────────────────────────────────────────────────────

    pub fn get_stats(&self) -> Result<LibraryStats, DbError> {
        let total_books: i64 = self
            .conn
            .query_row("SELECT COUNT(*) FROM books", [], |r| r.get(0))?;
        let unmatched_books: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM books WHERE metadata_status IN ('unmatched', 'tier0')",
            [],
            |r| r.get(0),
        )?;
        let pending_unmatched_books: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM books WHERE metadata_status IN ('unmatched', 'tier0') AND COALESCE(nh_not_found, 0) = 0",
            [],
            |r| r.get(0),
        )?;
        let not_found_books: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM books WHERE nh_not_found = 1",
            [],
            |r| r.get(0),
        )?;
        let recent_books: i64 = self.conn.query_row(
            "SELECT COUNT(*) FROM books WHERE last_read_at IS NOT NULL",
            [],
            |r| r.get(0),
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

    pub fn load_kv_setting(&self, key: &str) -> Result<Option<String>, DbError> {
        self.conn
            .query_row(
                "SELECT value FROM app_settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()
            .map_err(DbError::from)
    }

    pub fn save_kv_setting(&self, key: &str, value: &str) -> Result<(), DbError> {
        self.conn.execute(
            "INSERT INTO app_settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    /// Learn Japanese/raw artist & circle -> Romaji tag aliases from already-matched books
    /// (`tier1`, `tier2`, `manual`) using strict 1-to-1 frequency ranking to avoid anthology noise.
    pub fn learn_artist_aliases(
        &self,
    ) -> Result<crate::metadata::online_fetcher::ArtistAliasMap, DbError> {
        use crate::metadata::filename_parser::parse_doujin_filename;
        use crate::metadata::online_fetcher::ArtistAliasMap;

        let mut stmt = self.conn.prepare(
            "SELECT b.id, b.raw_filename, t.namespace, t.name
             FROM books b
             JOIN book_tags bt ON bt.book_id = b.id
             JOIN tags t ON t.id = bt.tag_id
             WHERE b.metadata_status IN ('tier1', 'tier2', 'manual')
               AND b.raw_filename != ''
               AND t.namespace IN ('artist', 'group')",
        )?;

        struct BookTagRow {
            raw_filename: String,
            romaji_artists: Vec<String>,
            romaji_groups: Vec<String>,
        }
        let mut by_book: HashMap<i64, BookTagRow> = HashMap::new();
        let rows = stmt.query_map([], |r| {
            Ok((
                r.get::<_, i64>(0)?,
                r.get::<_, String>(1)?,
                r.get::<_, String>(2)?,
                r.get::<_, String>(3)?,
            ))
        })?;

        for row in rows {
            let (bid, raw_fn, ns, tag_name) = row?;
            let entry = by_book.entry(bid).or_insert_with(|| BookTagRow {
                raw_filename: raw_fn,
                romaji_artists: Vec::new(),
                romaji_groups: Vec::new(),
            });
            let trimmed = tag_name.trim();
            if trimmed.len() >= 2 && trimmed.is_ascii() {
                if ns == "artist" {
                    entry.romaji_artists.push(trimmed.to_ascii_lowercase());
                } else if ns == "group" {
                    entry.romaji_groups.push(trimmed.to_ascii_lowercase());
                }
            }
        }

        let mut artist_counts: HashMap<String, HashMap<String, usize>> = HashMap::new();
        let mut group_counts: HashMap<String, HashMap<String, usize>> = HashMap::new();

        for book in by_book.values() {
            let parsed = parse_doujin_filename(&book.raw_filename);
            if parsed.artists.len() == 1 && book.romaji_artists.len() == 1 {
                let key = parsed.artists[0].trim().to_ascii_lowercase();
                if !key.is_empty() {
                    *artist_counts
                        .entry(key)
                        .or_default()
                        .entry(book.romaji_artists[0].clone())
                        .or_insert(0) += 1;
                }
            } else if parsed.artists.len() == 1
                && parsed.group.is_none()
                && book.romaji_artists.is_empty()
                && book.romaji_groups.len() == 1
            {
                let key = parsed.artists[0].trim().to_ascii_lowercase();
                if !key.is_empty() {
                    *group_counts
                        .entry(key)
                        .or_default()
                        .entry(book.romaji_groups[0].clone())
                        .or_insert(0) += 1;
                }
            }
            if let Some(ref g) = parsed.group
                && book.romaji_groups.len() == 1
            {
                let key = g.trim().to_ascii_lowercase();
                if !key.is_empty() {
                    *group_counts
                        .entry(key)
                        .or_default()
                        .entry(book.romaji_groups[0].clone())
                        .or_insert(0) += 1;
                }
            }
        }

        let to_top_map = |counts: HashMap<String, HashMap<String, usize>>| {
            counts
                .into_iter()
                .map(|(k, map)| {
                    let mut pairs: Vec<(String, usize)> = map.into_iter().collect();
                    pairs.sort_by(|a, b| b.1.cmp(&a.1).then_with(|| a.0.cmp(&b.0)));
                    let top: Vec<String> = pairs.into_iter().take(2).map(|(a, _)| a).collect();
                    (k, top)
                })
                .collect()
        };

        Ok(ArtistAliasMap {
            artist_aliases: to_top_map(artist_counts),
            group_aliases: to_top_map(group_counts),
        })
    }

    pub fn load_settings(&self) -> Result<AppSettings, DbError> {
        let mut settings = AppSettings::default();
        let mut has_explicit_proxy_mode = false;
        let mut stmt = self
            .conn
            .prepare("SELECT key, value FROM app_settings")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (k, v) = row?;
            match k.as_str() {
                "auto_scan_on_startup" => {
                    settings.auto_scan_on_startup = parse_bool_setting(&v, false);
                }
                "card_density" => settings.card_density = CardDensity::from_str_db(&v),
                "cover_fit" => settings.cover_fit = CoverFit::from_str_db(&v),
                "default_sort_order" => settings.default_sort_order = SortOrder::from_str_db(&v),
                "title_display_mode" => {
                    settings.title_display_mode = TitleDisplayMode::from_str_db(&v);
                }
                "thumb_quality" => settings.thumb_quality = ThumbQualityPreset::from_str_db(&v),
                "offline_db_path" => settings.offline_db_path = v,
                "eh_translation_path" => settings.eh_translation_path = v,
                "nhentai_api_key" => settings.nhentai_api_key = v,
                "proxy_mode" => {
                    settings.proxy_mode = ProxyMode::from_str_db(&v);
                    has_explicit_proxy_mode = true;
                }
                "proxy_url" => settings.proxy_url = v,
                "batch_interval_preset" => {
                    settings.batch_interval_preset = BatchIntervalPreset::from_str_db(&v);
                }
                "auto_fallback_ehentai" => {
                    settings.auto_fallback_ehentai = parse_bool_setting(&v, true);
                }
                "default_view_mode" => settings.default_view_mode = ViewMode::from_str_db(&v),
                "reading_direction" => settings.reading_direction = ReadingDirection::from_str_db(&v),
                "edge_sensitivity" => settings.edge_sensitivity = EdgeSensitivity::from_str_db(&v),
                "double_page_single_cover" => {
                    settings.double_page_single_cover = parse_bool_setting(&v, true);
                }
                "page_cache_mb" => {
                    if let Ok(mb) = v.parse::<u32>() {
                        settings.page_cache_mb = mb;
                    }
                }
                "preload_pages" => {
                    if let Ok(p) = v.parse::<u8>() {
                        settings.preload_pages = p.clamp(1, 4);
                    }
                }
                "reader_resize_filter" => {
                    settings.reader_resize_filter = ReaderResizeFilter::from_str_db(&v);
                }
                "reader_upscale_small_pages" => {
                    settings.reader_upscale_small_pages = parse_bool_setting(&v, true);
                }
                "reader_sharpen" => {
                    settings.reader_sharpen = ReaderSharpenLevel::from_str_db(&v);
                }
                "renderer_backend" => {
                    settings.renderer_backend = RendererBackend::from_str_db(&v);
                }
                _ => {}
            }
        }
        // Forward-compatible migration: existing DBs with a non-empty proxy_url and no proxy_mode
        // should preserve their custom proxy instead of silently switching to System.
        if !has_explicit_proxy_mode && !settings.proxy_url.trim().is_empty() {
            settings.proxy_mode = ProxyMode::Custom;
        }
        Ok(settings)
    }

    pub fn save_settings(&mut self, settings: &AppSettings) -> Result<(), DbError> {
        let tx = self.conn.transaction()?;
        let bool_str = |b: bool| if b { "1" } else { "0" };
        let pairs = [
            ("auto_scan_on_startup", bool_str(settings.auto_scan_on_startup)),
            ("card_density", settings.card_density.as_str()),
            ("cover_fit", settings.cover_fit.as_str()),
            ("default_sort_order", settings.default_sort_order.as_str()),
            ("title_display_mode", settings.title_display_mode.as_str()),
            ("thumb_quality", settings.thumb_quality.as_str()),
            ("offline_db_path", settings.offline_db_path.as_str()),
            ("eh_translation_path", settings.eh_translation_path.as_str()),
            ("nhentai_api_key", settings.nhentai_api_key.as_str()),
            ("proxy_mode", settings.proxy_mode.as_str()),
            ("proxy_url", settings.proxy_url.as_str()),
            ("batch_interval_preset", settings.batch_interval_preset.as_str()),
            ("auto_fallback_ehentai", bool_str(settings.auto_fallback_ehentai)),
            ("default_view_mode", settings.default_view_mode.as_str()),
            ("reading_direction", settings.reading_direction.as_str()),
            ("edge_sensitivity", settings.edge_sensitivity.as_str()),
            (
                "double_page_single_cover",
                bool_str(settings.double_page_single_cover),
            ),
            (
                "reader_resize_filter",
                settings.reader_resize_filter.as_str(),
            ),
            (
                "reader_upscale_small_pages",
                bool_str(settings.reader_upscale_small_pages),
            ),
            ("reader_sharpen", settings.reader_sharpen.as_str()),
            ("renderer_backend", settings.renderer_backend.as_str()),
        ];
        {
            let mut stmt = tx.prepare(
                "INSERT INTO app_settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value",
            )?;
            for (k, v) in pairs {
                stmt.execute(params![k, v])?;
            }
            stmt.execute(params!["page_cache_mb", settings.page_cache_mb.to_string()])?;
            stmt.execute(params![
                "preload_pages",
                settings.preload_pages.clamp(1, 4).to_string()
            ])?;
        }
        tx.commit()?;
        Ok(())
    }
}

fn attach_tags_tx(
    tx: &rusqlite::Transaction<'_>,
    book_id: i64,
    tags: &[TagInput],
) -> Result<(), DbError> {
    let mut insert_tag = tx.prepare_cached(
        "INSERT INTO tags (namespace, name, name_zh) VALUES (?1, ?2, ?3)
         ON CONFLICT(namespace, name) DO UPDATE SET
            name_zh = CASE WHEN excluded.name_zh != '' THEN excluded.name_zh ELSE tags.name_zh END",
    )?;
    let mut find_tag =
        tx.prepare_cached("SELECT id FROM tags WHERE namespace = ?1 AND name = ?2")?;
    let mut link_tag =
        tx.prepare_cached("INSERT OR IGNORE INTO book_tags (book_id, tag_id) VALUES (?1, ?2)")?;

    for tag in tags {
        let name = tag.name.trim().to_ascii_lowercase();
        if name.is_empty() {
            continue;
        }
        let zh = tag.name_zh.as_deref().unwrap_or("").trim();
        insert_tag.execute(params![tag.namespace.as_str(), name, zh])?;
        let tag_id: i64 = find_tag.query_row(params![tag.namespace.as_str(), name], |r| r.get(0))?;
        link_tag.execute(params![book_id, tag_id])?;
    }
    Ok(())
}

fn map_tag_row(r: &rusqlite::Row<'_>) -> rusqlite::Result<Tag> {
    let ns_str: String = r.get(1)?;
    Ok(Tag {
        id: r.get(0)?,
        namespace: TagNamespace::from_str_loose(&ns_str).unwrap_or(TagNamespace::Other),
        name: r.get(2)?,
        name_zh: r.get(3)?,
        book_count: r.get(4)?,
    })
}

pub fn unix_now_secs() -> i64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0)
}

fn parse_bool_setting(raw: &str, default: bool) -> bool {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => default,
    }
}
