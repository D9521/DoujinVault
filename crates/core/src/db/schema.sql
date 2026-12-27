CREATE TABLE IF NOT EXISTS library_roots (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    path        TEXT NOT NULL UNIQUE,
    added_at    INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS books (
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

CREATE TABLE IF NOT EXISTS tags (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    namespace   TEXT NOT NULL CHECK (namespace IN (
                    'parody','character','female','male','mixed',
                    'artist','group','language','category','other'
                )),
    name        TEXT NOT NULL,
    name_zh     TEXT NOT NULL DEFAULT '',
    UNIQUE(namespace, name)
);

CREATE TABLE IF NOT EXISTS book_tags (
    book_id     INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    tag_id      INTEGER NOT NULL REFERENCES tags(id)  ON DELETE CASCADE,
    PRIMARY KEY (book_id, tag_id)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS collections (
    id          INTEGER PRIMARY KEY AUTOINCREMENT,
    name        TEXT NOT NULL UNIQUE,
    created_at  INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS collection_books (
    collection_id INTEGER NOT NULL REFERENCES collections(id) ON DELETE CASCADE,
    book_id       INTEGER NOT NULL REFERENCES books(id)       ON DELETE CASCADE,
    added_at      INTEGER NOT NULL,
    PRIMARY KEY (collection_id, book_id)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS app_settings (
    key         TEXT PRIMARY KEY,
    value       TEXT NOT NULL
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS custom_meta_sources (
    id                  INTEGER PRIMARY KEY AUTOINCREMENT,
    name                TEXT NOT NULL UNIQUE,
    search_url_template TEXT NOT NULL,
    api_key             TEXT NOT NULL DEFAULT '',
    enabled             INTEGER NOT NULL DEFAULT 1,
    created_at          INTEGER NOT NULL
);

CREATE TABLE IF NOT EXISTS book_reader_prefs (
    book_id                  INTEGER PRIMARY KEY REFERENCES books(id) ON DELETE CASCADE,
    view_mode                TEXT,
    reading_direction        TEXT,
    double_page_offset       INTEGER NOT NULL DEFAULT 0,
    double_page_single_cover INTEGER,
    strip_width_px           INTEGER
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS book_bookmarks (
    book_id    INTEGER NOT NULL REFERENCES books(id) ON DELETE CASCADE,
    page_index INTEGER NOT NULL,
    note       TEXT NOT NULL DEFAULT '',
    created_at INTEGER NOT NULL,
    PRIMARY KEY (book_id, page_index)
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS search_history (
    query      TEXT PRIMARY KEY,
    used_at    INTEGER NOT NULL,
    use_count  INTEGER NOT NULL DEFAULT 1
) WITHOUT ROWID;

CREATE TABLE IF NOT EXISTS smart_collections (
    id         INTEGER PRIMARY KEY AUTOINCREMENT,
    name       TEXT NOT NULL UNIQUE,
    query_text TEXT NOT NULL,
    created_at INTEGER NOT NULL
);

CREATE INDEX IF NOT EXISTS idx_book_tags_tag_book   ON book_tags(tag_id, book_id);
CREATE INDEX IF NOT EXISTS idx_tags_ns_name         ON tags(namespace, name);
CREATE INDEX IF NOT EXISTS idx_tags_name_zh         ON tags(name_zh) WHERE name_zh != '';
CREATE INDEX IF NOT EXISTS idx_books_imported_at    ON books(imported_at DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_books_last_read_at   ON books(last_read_at DESC) WHERE last_read_at IS NOT NULL;
CREATE INDEX IF NOT EXISTS idx_books_rating         ON books(rating DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_books_page_count     ON books(page_count DESC, id DESC);
CREATE INDEX IF NOT EXISTS idx_books_meta_status    ON books(metadata_status);
CREATE INDEX IF NOT EXISTS idx_books_title_norm     ON books(title_norm);
CREATE INDEX IF NOT EXISTS idx_books_cover_sha1     ON books(cover_sha1) WHERE cover_sha1 != '';
CREATE INDEX IF NOT EXISTS idx_col_books_book       ON collection_books(book_id, collection_id);

CREATE VIRTUAL TABLE IF NOT EXISTS books_fts USING fts5(
    title,
    title_jp,
    raw_filename,
    content='books',
    content_rowid='id',
    tokenize='trigram'
);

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
