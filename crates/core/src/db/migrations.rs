//! Lossless forward-compatible SQLite schema migrations (`user_version` 1 -> 5).

use crate::error::DbError;
use rusqlite::{Connection, OptionalExtension, Transaction};

const CURRENT_SCHEMA_VERSION: i64 = 5;

const BOOKS_V2_REBUILD_SQL: &str = "
DROP TRIGGER IF EXISTS books_ai;
DROP TRIGGER IF EXISTS books_ad;
DROP TRIGGER IF EXISTS books_au;

ALTER TABLE books RENAME TO books_legacy_v1;

CREATE TABLE books (
    id               INTEGER PRIMARY KEY AUTOINCREMENT,
    file_path        TEXT NOT NULL UNIQUE,
    file_format      TEXT NOT NULL CHECK (file_format IN ('cbz','zip','cbr','rar','epub','pdf','dir')),
    file_size        INTEGER NOT NULL,
    mtime_secs       INTEGER NOT NULL,
    raw_filename     TEXT NOT NULL,
    title            TEXT NOT NULL,
    title_jp         TEXT NOT NULL DEFAULT '',
    title_norm       TEXT NOT NULL,
    page_count       INTEGER NOT NULL DEFAULT 0,
    cover_page_index INTEGER NOT NULL DEFAULT 0,
    cover_sha1       TEXT NOT NULL DEFAULT '',
    thumb_rel_path   TEXT NOT NULL DEFAULT '',
    language_badge   TEXT NOT NULL DEFAULT '',
    rating           INTEGER NOT NULL DEFAULT 0 CHECK (rating BETWEEN 0 AND 5),
    last_read_page   INTEGER NOT NULL DEFAULT 0,
    last_read_at     INTEGER,
    metadata_status  TEXT NOT NULL DEFAULT 'tier0'
                     CHECK (metadata_status IN ('unmatched','tier0','tier1','tier2','manual')),
    nh_not_found     INTEGER NOT NULL DEFAULT 0,
    source_url       TEXT NOT NULL DEFAULT '',
    imported_at      INTEGER NOT NULL,
    updated_at       INTEGER NOT NULL
);

INSERT INTO books (
    id, file_path, file_format, file_size, mtime_secs, raw_filename,
    title, title_jp, title_norm, page_count, cover_page_index, cover_sha1,
    thumb_rel_path, language_badge, rating, last_read_page, last_read_at,
    metadata_status, nh_not_found, source_url, imported_at, updated_at
)
SELECT
    id, file_path, file_format, file_size, mtime_secs, raw_filename,
    title, title_jp, title_norm, page_count, 0, cover_sha1,
    thumb_rel_path, language_badge, rating, last_read_page, last_read_at,
    metadata_status, COALESCE(nh_not_found, 0), source_url, imported_at, updated_at
FROM books_legacy_v1;

DROP TABLE books_legacy_v1;

CREATE INDEX IF NOT EXISTS idx_books_imported_at    ON books(imported_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_books_last_read_at   ON books(last_read_at DESC) WHERE last_read_at IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_books_rating         ON books(rating DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_books_page_count     ON books(page_count DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_books_meta_status    ON books(metadata_status);
CREATE INDEX IF NOT EXISTS idx_books_title_norm     ON books(title_norm);
CREATE INDEX IF NOT EXISTS idx_books_cover_sha1     ON books(cover_sha1) WHERE cover_sha1 != '';

CREATE TRIGGER IF NOT EXISTS books_ai AFTER INSERT ON books BEGIN
    INSERT INTO books_fts(rowid, title, title_jp, raw_filename)
    VALUES (new.id, new.title, new.title_jp, new.raw_filename);
END;

CREATE TRIGGER IF NOT EXISTS books_ad AFTER DELETE ON books BEGIN
    INSERT INTO books_fts(books_fts, rowid, title, title_jp, raw_filename)
    VALUES ('delete', old.id, old.title, old.title_jp, old.raw_filename);
END;

CREATE TRIGGER IF NOT EXISTS books_au AFTER UPDATE OF title, title_jp, raw_filename ON books BEGIN
    INSERT INTO books_fts(books_fts, rowid, title, title_jp, raw_filename)
    VALUES ('delete', old.id, old.title, old.title_jp, old.raw_filename);
    INSERT INTO books_fts(rowid, title, title_jp, raw_filename)
    VALUES (new.id, new.title, new.title_jp, new.raw_filename);
END;

INSERT INTO books_fts(books_fts) VALUES ('rebuild');
";

const CHILD_FK_REPAIRS: [(&str, &str); 4] = [
    (
        "book_tags",
        "CREATE TABLE book_tags_repaired (
            book_id     INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
            tag_id      INTEGER NOT NULL REFERENCES tags(id)  ON DELETE CASCADE,
            PRIMARY KEY (book_id, tag_id)
        ) WITHOUT ROWID;
        INSERT INTO book_tags_repaired (book_id, tag_id)
        SELECT book_id, tag_id FROM book_tags;
        DROP TABLE book_tags;
        ALTER TABLE book_tags_repaired RENAME TO book_tags;
        CREATE INDEX IF NOT EXISTS idx_book_tags_tag_book ON book_tags(tag_id, book_id);",
    ),
    (
        "collection_books",
        "CREATE TABLE collection_books_repaired (
            collection_id INTEGER NOT NULL REFERENCES collections(id) ON DELETE CASCADE,
            book_id       INTEGER NOT NULL REFERENCES books(id)       ON DELETE CASCADE,
            added_at      INTEGER NOT NULL,
            PRIMARY KEY (collection_id, book_id)
        ) WITHOUT ROWID;
        INSERT INTO collection_books_repaired (collection_id, book_id, added_at)
        SELECT collection_id, book_id, added_at FROM collection_books;
        DROP TABLE collection_books;
        ALTER TABLE collection_books_repaired RENAME TO collection_books;
        CREATE INDEX IF NOT EXISTS idx_col_books_book ON collection_books(book_id, collection_id);",
    ),
    (
        "book_reader_prefs",
        "CREATE TABLE book_reader_prefs_repaired (
            book_id                  INTEGER PRIMARY KEY REFERENCES books(id) ON DELETE CASCADE,
            view_mode                TEXT,
            reading_direction        TEXT,
            double_page_offset       INTEGER NOT NULL DEFAULT 0,
            double_page_single_cover INTEGER,
            strip_width_px           INTEGER
        ) WITHOUT ROWID;
        INSERT INTO book_reader_prefs_repaired (
            book_id, view_mode, reading_direction, double_page_offset,
            double_page_single_cover, strip_width_px
        )
        SELECT
            book_id, view_mode, reading_direction, double_page_offset,
            double_page_single_cover, strip_width_px
        FROM book_reader_prefs;
        DROP TABLE book_reader_prefs;
        ALTER TABLE book_reader_prefs_repaired RENAME TO book_reader_prefs;",
    ),
    (
        "book_bookmarks",
        "CREATE TABLE book_bookmarks_repaired (
            book_id    INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
            page_index INTEGER NOT NULL,
            note       TEXT NOT NULL DEFAULT '',
            created_at INTEGER NOT NULL,
            PRIMARY KEY (book_id, page_index)
        ) WITHOUT ROWID;
        INSERT INTO book_bookmarks_repaired (book_id, page_index, note, created_at)
        SELECT book_id, page_index, note, created_at FROM book_bookmarks;
        DROP TABLE book_bookmarks;
        ALTER TABLE book_bookmarks_repaired RENAME TO book_bookmarks;",
    ),
];

pub(super) fn run_migrations(conn: &mut Connection) -> Result<(), DbError> {
    ensure_nh_not_found_column(conn)?;

    let books_ddl = read_table_ddl(conn, "books")?;
    let needs_books_rebuild =
        !books_ddl.contains("'dir'") || !books_ddl.contains("cover_page_index");
    if needs_books_rebuild {
        run_schema_rebuild_tx(conn, |tx| {
            tx.execute_batch(BOOKS_V2_REBUILD_SQL)?;
            repair_dangling_book_fks_tx(tx)?;
            migrate_legacy_title_display_mode(tx)?;
            tx.pragma_update(None, "user_version", CURRENT_SCHEMA_VERSION)?;
            Ok(())
        })?;
        return Ok(());
    }

    if has_dangling_books_legacy_fk(conn)? {
        run_schema_rebuild_tx(conn, |tx| {
            repair_dangling_book_fks_tx(tx)?;
            Ok(())
        })?;
    }

    let current_ver: i64 = conn.query_row("PRAGMA user_version", [], |r| r.get(0))?;
    if current_ver < 4 {
        migrate_legacy_title_display_mode(conn)?;
    }
    if current_ver < CURRENT_SCHEMA_VERSION {
        conn.pragma_update(None, "user_version", CURRENT_SCHEMA_VERSION)?;
    }
    Ok(())
}

/// Run a table-rebuilding migration inside a transaction with `foreign_keys = OFF` and
/// `legacy_alter_table = ON` (preventing SQLite 3.26+ from rewriting child foreign keys to
/// temporary table names), unconditionally restoring both PRAGMAs afterward.
fn run_schema_rebuild_tx(
    conn: &mut Connection,
    body: impl FnOnce(&Transaction<'_>) -> Result<(), DbError>,
) -> Result<(), DbError> {
    conn.execute_batch("PRAGMA foreign_keys = OFF; PRAGMA legacy_alter_table = ON;")?;
    let outcome = (|| -> Result<(), DbError> {
        let tx = conn.transaction()?;
        body(&tx)?;
        tx.commit()?;
        Ok(())
    })();
    let restore = conn.execute_batch("PRAGMA legacy_alter_table = OFF; PRAGMA foreign_keys = ON;");
    outcome?;
    restore?;
    Ok(())
}

fn read_table_ddl(conn: &Connection, table_name: &str) -> Result<String, DbError> {
    Ok(conn
        .query_row(
            "SELECT sql FROM sqlite_master WHERE type = 'table' AND name = ?1",
            [table_name],
            |r| r.get(0),
        )
        .optional()?
        .unwrap_or_default())
}

fn has_dangling_books_legacy_fk(conn: &Connection) -> Result<bool, DbError> {
    let found: i64 = conn.query_row(
        "SELECT EXISTS(
            SELECT 1 FROM sqlite_master
            WHERE type = 'table' AND sql LIKE '%books_legacy_v1%'
        )",
        [],
        |r| r.get(0),
    )?;
    Ok(found != 0)
}

/// Repair child tables whose foreign keys were rewritten to `books_legacy_v1`
/// by an earlier v1 -> v2 rebuild that ran without `PRAGMA legacy_alter_table = ON`.
fn repair_dangling_book_fks_tx(tx: &Transaction<'_>) -> Result<(), DbError> {
    for (table_name, repair_sql) in CHILD_FK_REPAIRS {
        let ddl = read_table_ddl(tx, table_name)?;
        if ddl.contains("books_legacy_v1") {
            tx.execute_batch(repair_sql)?;
        }
    }
    Ok(())
}

/// Migrate pre-v4 default `title_display_mode = 'standard'` to `'original_filename'`
/// once so existing libraries adopt original filenames immediately while preserving
/// any explicit user switch after v4.
fn migrate_legacy_title_display_mode(conn: &Connection) -> Result<(), DbError> {
    let has_settings_table: bool = conn
        .query_row(
            "SELECT EXISTS(SELECT 1 FROM sqlite_master WHERE type = 'table' AND name = 'app_settings')",
            [],
            |r| r.get::<_, i64>(0),
        )
        .map(|v| v != 0)?;
    if !has_settings_table {
        return Ok(());
    }
    conn.execute(
        "UPDATE app_settings
         SET value = 'original_filename'
         WHERE key = 'title_display_mode' AND value = 'standard'",
        [],
    )?;
    Ok(())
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

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::Database;
    use crate::model::{BookFormat, LibraryScope, SortOrder};
    use tempfile::tempdir;

    #[test]
    fn migrates_legacy_v1_database_losslessly_to_v2() {
        let dir = tempdir().unwrap();
        let db_path = dir.path().join("legacy_v1.sqlite");

        {
            let conn = Connection::open(&db_path).unwrap();
            conn.execute_batch(
                "PRAGMA foreign_keys = ON;
                 CREATE TABLE library_roots (id INTEGER PRIMARY KEY AUTOINCREMENT, path TEXT NOT NULL UNIQUE, added_at INTEGER NOT NULL);
                 CREATE TABLE books (
                    id INTEGER PRIMARY KEY AUTOINCREMENT,
                    file_path TEXT NOT NULL UNIQUE,
                    file_format TEXT NOT NULL CHECK (file_format IN ('cbz','zip','cbr','rar','epub','pdf')),
                    file_size INTEGER NOT NULL,
                    mtime_secs INTEGER NOT NULL,
                    raw_filename TEXT NOT NULL,
                    title TEXT NOT NULL,
                    title_jp TEXT NOT NULL DEFAULT '',
                    title_norm TEXT NOT NULL,
                    page_count INTEGER NOT NULL DEFAULT 0,
                    cover_sha1 TEXT NOT NULL DEFAULT '',
                    thumb_rel_path TEXT NOT NULL DEFAULT '',
                    language_badge TEXT NOT NULL DEFAULT '',
                    rating INTEGER NOT NULL DEFAULT 0 CHECK (rating BETWEEN 0 AND 5),
                    last_read_page INTEGER NOT NULL DEFAULT 0,
                    last_read_at INTEGER,
                    metadata_status TEXT NOT NULL DEFAULT 'tier0' CHECK (metadata_status IN ('unmatched','tier0','tier1','tier2','manual')),
                    nh_not_found INTEGER NOT NULL DEFAULT 0,
                    source_url TEXT NOT NULL DEFAULT '',
                    imported_at INTEGER NOT NULL,
                    updated_at INTEGER NOT NULL
                 );
                 CREATE TABLE tags (id INTEGER PRIMARY KEY AUTOINCREMENT, namespace TEXT NOT NULL, name TEXT NOT NULL, name_zh TEXT NOT NULL DEFAULT '', UNIQUE(namespace, name));
                 CREATE TABLE book_tags (book_id INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE, tag_id INTEGER NOT NULL REFERENCES tags(id) ON DELETE CASCADE, PRIMARY KEY (book_id, tag_id)) WITHOUT ROWID;
                 CREATE TABLE collections (id INTEGER PRIMARY KEY AUTOINCREMENT, name TEXT NOT NULL UNIQUE, created_at INTEGER NOT NULL);
                 CREATE TABLE collection_books (collection_id INTEGER NOT NULL REFERENCES collections(id) ON DELETE CASCADE, book_id INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE, added_at INTEGER NOT NULL, PRIMARY KEY (collection_id, book_id)) WITHOUT ROWID;
                 CREATE VIRTUAL TABLE books_fts USING fts5(title, title_jp, raw_filename, content='books', content_rowid='id', tokenize='trigram');
                 INSERT INTO books (id, file_path, file_format, file_size, mtime_secs, raw_filename, title, title_norm, page_count, rating, imported_at, updated_at)
                 VALUES (42, 'C:\\books\\sample.cbz', 'cbz', 1024, 100, 'sample.cbz', '藍色檔案本', '藍色檔案本', 24, 5, 100, 100);
                 INSERT INTO tags (id, namespace, name) VALUES (7, 'artist', 'tester');
                 INSERT INTO book_tags (book_id, tag_id) VALUES (42, 7);
                 INSERT INTO collections (id, name, created_at) VALUES (3, '精選', 100);
                 INSERT INTO collection_books (collection_id, book_id, added_at) VALUES (3, 42, 100);",
            )
            .unwrap();
        }

        let db = Database::open(&db_path).unwrap();
        let detail = db.get_book_detail(42).unwrap();
        assert_eq!(detail.title, "藍色檔案本");
        assert_eq!(detail.rating, 5);
        assert_eq!(detail.cover_page_index, 0);
        assert_eq!(detail.tags.len(), 1);
        assert_eq!(detail.collection_ids, vec![3]);

        // Verify 'dir' format is now accepted and child-table FKs still point to `books`
        // (never rewritten to `books_legacy_v1`).
        let mut db = db;
        let new_id = db
            .upsert_book(&crate::db::NewBookRecord {
                file_path: r"C:\books\dir_book".to_string(),
                file_format: BookFormat::Dir,
                file_size: 2048,
                mtime_secs: 200,
                raw_filename: "dir_book".to_string(),
                title: "Dir Book".to_string(),
                title_jp: String::new(),
                title_norm: "dir book".to_string(),
                page_count: 12,
                cover_sha1: String::new(),
                thumb_rel_path: String::new(),
                language_badge: String::new(),
                metadata_status: crate::model::MetadataStatus::Tier0,
                source_url: String::new(),
                tags: vec![crate::model::TagInput::new(
                    crate::model::TagNamespace::Artist,
                    "new_artist",
                )],
            })
            .unwrap();
        db.add_book_to_collection(3, new_id).unwrap();
        db.toggle_book_bookmark(new_id, 2, "note").unwrap();
        db.delete_books_by_ids(&[new_id]).unwrap();
        assert!(!has_dangling_books_legacy_fk(db.connection()).unwrap());

        // Verify FTS5 index was rebuilt cleanly.
        let q = crate::db::query::SearchQuery::parse(
            "藍色檔",
            LibraryScope::All,
            SortOrder::ImportedDesc,
        );
        let (rows, total) = db.query_books(&q, 10, 0).unwrap();
        assert_eq!(total, 1);
        assert_eq!(rows[0].id, 42);
    }

    #[test]
    fn migrates_v3_legacy_standard_title_mode_to_original_filename_once() {
        use crate::model::{AppSettings, TitleDisplayMode};

        let dir = tempdir().unwrap();
        let db_path = dir.path().join("legacy_v3.sqlite");

        {
            let mut db = Database::open(&db_path).unwrap();
            db.save_settings(&AppSettings {
                title_display_mode: TitleDisplayMode::Standard,
                ..Default::default()
            })
            .unwrap();
            // Simulate a v3 database before the v4 default-title migration.
            db.connection()
                .pragma_update(None, "user_version", 3i64)
                .unwrap();
        }

        // First open at v4 migrates legacy `'standard'` to `OriginalFilename`.
        let mut migrated = Database::open(&db_path).unwrap();
        assert_eq!(
            migrated.load_settings().unwrap().title_display_mode,
            TitleDisplayMode::OriginalFilename
        );

        // Explicit user choice back to `Standard` at v4 persists across reopen.
        migrated
            .save_settings(&AppSettings {
                title_display_mode: TitleDisplayMode::Standard,
                ..Default::default()
            })
            .unwrap();
        drop(migrated);

        let reopened = Database::open(&db_path).unwrap();
        assert_eq!(
            reopened.load_settings().unwrap().title_display_mode,
            TitleDisplayMode::Standard
        );
    }

    #[test]
    fn repairs_dangling_books_legacy_v1_foreign_keys_losslessly() {
        use crate::model::{BookReaderPrefs, MetadataStatus, TagInput, TagNamespace, ViewMode};

        let dir = tempdir().unwrap();
        let db_path = dir.path().join("corrupt_fk_v4.sqlite");

        // Reproduce the exact SQLite 3.26+ corruption where `ALTER TABLE books RENAME TO
        // books_legacy_v1` without `legacy_alter_table = ON` rewrote all 4 child tables' FKs.
        {
            let mut db = Database::open(&db_path).unwrap();
            let id = db
                .upsert_book(&crate::db::NewBookRecord {
                    file_path: r"C:\books\existing.cbz".to_string(),
                    file_format: BookFormat::Cbz,
                    file_size: 4096,
                    mtime_secs: 300,
                    raw_filename: "existing.cbz".to_string(),
                    title: "Existing".to_string(),
                    title_jp: String::new(),
                    title_norm: "existing".to_string(),
                    page_count: 10,
                    cover_sha1: String::new(),
                    thumb_rel_path: String::new(),
                    language_badge: String::new(),
                    metadata_status: MetadataStatus::Tier0,
                    source_url: String::new(),
                    tags: vec![TagInput::new(TagNamespace::Artist, "alpha")],
                })
                .unwrap();
            let col_id = db.create_collection("最愛").unwrap();
            db.add_book_to_collection(col_id, id).unwrap();
            db.toggle_book_bookmark(id, 4, "bookmark").unwrap();
            db.save_book_reader_prefs(
                id,
                &BookReaderPrefs {
                    view_mode: Some(ViewMode::VerticalStrip),
                    ..Default::default()
                },
            )
            .unwrap();

            // Trigger the exact bug by running BOOKS_V2_REBUILD_SQL with legacy_alter_table=OFF
            db.connection()
                .execute_batch("PRAGMA foreign_keys = OFF; PRAGMA legacy_alter_table = OFF;")
                .unwrap();
            db.connection().execute_batch(BOOKS_V2_REBUILD_SQL).unwrap();
            db.connection()
                .pragma_update(None, "user_version", 4i64)
                .unwrap();
            assert!(has_dangling_books_legacy_fk(db.connection()).unwrap());
        }

        // Reopening with `Database::open` must automatically detect and repair all 4 child tables.
        let mut repaired = Database::open(&db_path).unwrap();
        assert!(!has_dangling_books_legacy_fk(repaired.connection()).unwrap());

        // Verify all existing rows survived losslessly.
        let detail = repaired.get_book_detail(1).unwrap();
        assert_eq!(detail.tags.len(), 1);
        assert_eq!(detail.tags[0].name, "alpha");
        assert_eq!(detail.collection_ids.len(), 1);
        assert_eq!(repaired.list_book_bookmarks(1).unwrap().len(), 1);
        assert_eq!(
            repaired.load_book_reader_prefs(1).unwrap().view_mode,
            Some(ViewMode::VerticalStrip)
        );

        // Verify inserting a new book with tags & deleting it now succeeds with FK enforcement ON.
        let new_id = repaired
            .upsert_book(&crate::db::NewBookRecord {
                file_path: r"C:\books\scanned_after_repair.cbz".to_string(),
                file_format: BookFormat::Cbz,
                file_size: 2048,
                mtime_secs: 400,
                raw_filename: "scanned_after_repair.cbz".to_string(),
                title: "Scanned".to_string(),
                title_jp: String::new(),
                title_norm: "scanned".to_string(),
                page_count: 20,
                cover_sha1: String::new(),
                thumb_rel_path: String::new(),
                language_badge: String::new(),
                metadata_status: MetadataStatus::Tier0,
                source_url: String::new(),
                tags: vec![TagInput::new(TagNamespace::Artist, "goma")],
            })
            .unwrap();
        repaired.delete_books_by_ids(&[new_id]).unwrap();

        let fk_issues: i64 = repaired
            .connection()
            .query_row("SELECT COUNT(*) FROM pragma_foreign_key_check", [], |r| {
                r.get(0)
            })
            .unwrap();
        assert_eq!(fk_issues, 0);
    }
}
