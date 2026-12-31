//! Integration tests for incremental scanning, offline matching, ZIP->CBZ renaming, and thumbnail rebuild/cleanup.

mod common;

use common::{make_solid_png, write_cbz};
use doujinvault_core::cache::decode_and_prescale;
use doujinvault_core::db::Database;
use doujinvault_core::db::query::SearchQuery;
use doujinvault_core::metadata::eh_translation::parse_eh_translation_json;
use doujinvault_core::metadata::offline_db::run_offline_batch_match;
use doujinvault_core::model::{
    BookFormat, LibraryScope, SortOrder, TagNamespace, ThumbQualityPreset,
};
use doujinvault_core::scanner::{
    batch_rename_zip_to_cbz, cleanup_orphan_thumbnails, compute_thumb_cache_stats,
    rebuild_thumbnails, scan_library_roots, scan_library_roots_with_quality,
};
use rusqlite::{Connection, params};
use std::sync::Arc;
use std::sync::atomic::AtomicBool;
use tempfile::TempDir;

#[test]
fn scanner_incremental_scan_offline_match_and_zip_to_cbz_rename() {
    let tmp = TempDir::new().unwrap();
    let lib_dir = tmp.path().join("library");
    let thumbs_dir = tmp.path().join("thumbs");
    std::fs::create_dir_all(&lib_dir).unwrap();

    let cover = make_solid_png(120, 160, [224, 72, 104, 255]);
    let page2 = make_solid_png(120, 160, [64, 128, 255, 255]);

    let zip_book =
        lib_dir.join("(C103) [StarClub (Hoshino)] Moonlight Story (Blue Archive) [漢化].zip");
    write_cbz(&zip_book, &[("01.png", &cover), ("02.png", &page2)]);
    std::fs::write(lib_dir.join("missing_dll_test.pdf"), b"%PDF-1.4\n%%EOF\n").unwrap();

    let mut db = Database::open_in_memory().unwrap();
    let report1 = scan_library_roots(
        &mut db,
        std::slice::from_ref(&lib_dir),
        &thumbs_dir,
        None,
        None,
        None,
    )
    .expect("first scan should succeed");
    assert_eq!(report1.added_or_updated, 1);
    assert_eq!(report1.skipped_unchanged, 0);

    let report2 = scan_library_roots(
        &mut db,
        std::slice::from_ref(&lib_dir),
        &thumbs_dir,
        None,
        None,
        None,
    )
    .expect("second scan should succeed");
    assert_eq!(report2.added_or_updated, 0);
    assert_eq!(report2.skipped_unchanged, 1);

    let dump_path = tmp.path().join("api_dump.sqlite");
    let dump = Connection::open(&dump_path).unwrap();
    dump.execute_batch(
        "CREATE TABLE gallery (
            gid INTEGER PRIMARY KEY,
            token TEXT,
            title TEXT,
            title_jpn TEXT,
            category TEXT,
            filecount INTEGER,
            tags TEXT
        );",
    )
    .unwrap();
    dump.execute(
        "INSERT INTO gallery VALUES (?1, ?2, ?3, ?4, ?5, ?6, ?7)",
        params![
            999001i64,
            "abcdef1234",
            "[StarClub (Hoshino)] Moonlight Story",
            "月光物語",
            "Doujinshi",
            3i64,
            r#"["female:glasses","artist:hoshino","language:chinese"]"#
        ],
    )
    .unwrap();
    drop(dump);

    let dict = parse_eh_translation_json(
        r#"{"data":[{"namespace":"female","data":{"glasses":{"name":"眼鏡"}}}]}"#,
    )
    .unwrap();

    let match_res = run_offline_batch_match(&mut db, &dump_path, Some(&dict)).unwrap();
    assert_eq!(match_res.matched_count, 1);

    let q = SearchQuery::parse(
        "female:眼鏡 artist:hoshino",
        LibraryScope::All,
        SortOrder::ImportedDesc,
    );
    let (hits, total) = db.query_books(&q, 50, 0).unwrap();
    assert_eq!(total, 1);
    assert_eq!(hits[0].file_format, BookFormat::Zip);

    let rename_res = batch_rename_zip_to_cbz(&db).unwrap();
    assert_eq!(rename_res.renamed, 1);
    assert!(zip_book.with_extension("cbz").is_file());
    assert!(!zip_book.exists());

    let detail = db.get_book_detail(hits[0].id).unwrap();
    assert_eq!(detail.file_format, BookFormat::Cbz);
    assert!(detail.file_path.ends_with(".cbz"));
    assert!(
        detail
            .tags
            .iter()
            .any(|t| t.namespace == TagNamespace::Female && t.name_zh == "眼鏡")
    );
}

#[test]
fn rebuild_thumbnails_upgrades_resolution_and_cleanup_removes_orphans() {
    let tmp = TempDir::new().unwrap();
    let lib_dir = tmp.path().join("lib");
    let thumbs_dir = tmp.path().join("thumbs");
    std::fs::create_dir_all(&lib_dir).unwrap();

    let hi_cover = make_solid_png(1000, 1400, [180, 90, 210, 255]);
    write_cbz(&lib_dir.join("hi_res_book.cbz"), &[("01.png", &hi_cover)]);

    let mut db = Database::open_in_memory().unwrap();
    let scan_rep = scan_library_roots_with_quality(
        &mut db,
        std::slice::from_ref(&lib_dir),
        &thumbs_dir,
        ThumbQualityPreset::Compact,
        None,
        None,
        None,
    )
    .unwrap();
    assert_eq!(scan_rep.added_or_updated, 1);

    let (books, _) = db
        .query_books(
            &SearchQuery::parse("", LibraryScope::All, SortOrder::ImportedDesc),
            10,
            0,
        )
        .unwrap();
    let thumb_path = thumbs_dir.join(&books[0].thumb_rel_path);
    let compact_decoded = decode_and_prescale(
        doujinvault_core::archive::PagePayload::Encoded(std::fs::read(&thumb_path).unwrap()),
        0,
    )
    .unwrap();
    assert_eq!(compact_decoded.width, 360);

    let rebuild_rep =
        rebuild_thumbnails(&db, &thumbs_dir, ThumbQualityPreset::UltraHd, None, None).unwrap();
    assert_eq!(rebuild_rep.total, 1);
    assert_eq!(rebuild_rep.rebuilt, 1);
    assert_eq!(rebuild_rep.failed, 0);
    assert!(!rebuild_rep.cancelled);

    let ultra_decoded = decode_and_prescale(
        doujinvault_core::archive::PagePayload::Encoded(std::fs::read(&thumb_path).unwrap()),
        0,
    )
    .unwrap();
    assert_eq!(ultra_decoded.width, 720);

    let cancel_flag = Arc::new(AtomicBool::new(true));
    let cancelled_rep = rebuild_thumbnails(
        &db,
        &thumbs_dir,
        ThumbQualityPreset::StandardHd,
        None,
        Some(&cancel_flag),
    )
    .unwrap();
    assert!(cancelled_rep.cancelled);
    assert_eq!(cancelled_rep.rebuilt, 0);

    let orphan_dir = thumbs_dir.join("ff");
    std::fs::create_dir_all(&orphan_dir).unwrap();
    let orphan_file = orphan_dir.join("ff00000000000000000000000000000000000000.webp");
    std::fs::write(&orphan_file, vec![0u8; 4096]).unwrap();

    let referenced = db.list_referenced_thumb_rel_paths().unwrap();
    let stats_before = compute_thumb_cache_stats(&thumbs_dir, &referenced);
    assert_eq!(stats_before.file_count, 2);
    assert_eq!(stats_before.orphan_count, 1);
    assert_eq!(stats_before.orphan_bytes, 4096);

    let cleanup = cleanup_orphan_thumbnails(&thumbs_dir, &referenced).unwrap();
    assert_eq!(cleanup.removed_files, 1);
    assert_eq!(cleanup.freed_bytes, 4096);
    assert!(!orphan_file.exists());
    assert!(thumb_path.is_file());
}

#[test]
fn scanner_excludes_thumbnail_cache_dirs_prunes_stale_rows_and_preserves_real_thumb_manga() {
    use doujinvault_core::db::NewBookRecord;
    use doujinvault_core::model::MetadataStatus;

    let tmp = TempDir::new().unwrap();
    let lib_dir = tmp.path().join("adult_manga");
    let thumbs_dir = tmp.path().join("app_thumbs");
    std::fs::create_dir_all(&lib_dir).unwrap();

    let img = make_solid_png(120, 160, [200, 100, 120, 255]);

    // 1. LANraragi-style sharded thumbnail cache: `thumb/0a/<40-hex-sha1>.jpg` & `thumb/ff/<sha1>.webp`
    let shard_0a = lib_dir.join("thumb").join("0a");
    let shard_ff = lib_dir.join("thumb").join("ff");
    std::fs::create_dir_all(&shard_0a).unwrap();
    std::fs::create_dir_all(&shard_ff).unwrap();
    let cached_thumb_a = shard_0a.join("0a1b2c3d4e5f67890123456789abcdef01234567.jpg");
    let cached_thumb_b = shard_ff.join("ff1b2c3d4e5f67890123456789abcdef01234567.webp");
    std::fs::write(&cached_thumb_a, &img).unwrap();
    std::fs::write(&cached_thumb_b, &img).unwrap();

    // 2. Hidden `.thumbnails` directory
    let dot_thumbs = lib_dir.join(".thumbnails");
    std::fs::create_dir_all(&dot_thumbs).unwrap();
    std::fs::write(dot_thumbs.join("preview.jpg"), &img).unwrap();

    // 3. Legitimate manga folder literally named `thumb` (normal page names `01.png`, `02.png`)
    let real_thumb_book = lib_dir.join("author_a").join("thumb");
    std::fs::create_dir_all(&real_thumb_book).unwrap();
    std::fs::write(real_thumb_book.join("01.png"), &img).unwrap();
    std::fs::write(real_thumb_book.join("02.png"), &img).unwrap();

    // 4. Legitimate CBZ archive alongside cache dir
    write_cbz(
        &lib_dir.join("[Circle (Artist)] Real Book.cbz"),
        &[("01.png", &img)],
    );

    // Seed a stale mis-scanned DB row pointing to `thumb/0a` (simulating pre-fix library DB)
    let mut db = Database::open_in_memory().unwrap();
    db.upsert_book(&NewBookRecord {
        file_path: shard_0a.to_string_lossy().into_owned(),
        file_format: BookFormat::Dir,
        file_size: 1024,
        mtime_secs: 100,
        raw_filename: "0a".to_string(),
        title: "0a".to_string(),
        title_jp: String::new(),
        title_norm: "0a".to_string(),
        page_count: 1,
        cover_sha1: "0a1b2c3d4e5f67890123456789abcdef01234567".to_string(),
        thumb_rel_path: String::new(),
        language_badge: String::new(),
        metadata_status: MetadataStatus::Unmatched,
        source_url: String::new(),
        tags: Vec::new(),
    })
    .unwrap();

    let report = scan_library_roots(
        &mut db,
        std::slice::from_ref(&lib_dir),
        &thumbs_dir,
        None,
        None,
        None,
    )
    .expect("scan should succeed");

    // Must discover ONLY the 2 real books (CBZ + `author_a/thumb`), skip `thumb/0a..ff` and `.thumbnails`
    assert_eq!(report.total_discovered, 2, "report={report:?}");
    assert_eq!(report.added_or_updated, 2);
    // Must safely prune the stale `thumb/0a` DB row without touching disk files
    assert_eq!(report.removed_missing, 1);
    assert!(
        cached_thumb_a.is_file(),
        "disk cache file must remain untouched"
    );
    assert!(
        cached_thumb_b.is_file(),
        "disk cache file must remain untouched"
    );

    let (books, total) = db
        .query_books(
            &SearchQuery::parse("", LibraryScope::All, SortOrder::ImportedDesc),
            20,
            0,
        )
        .unwrap();
    assert_eq!(total, 2);
    assert!(books.iter().any(|b| b.title == "Real Book"));
    assert!(books.iter().any(|b| b.title == "thumb"));
    assert!(!books.iter().any(|b| b.title == "0a" || b.title == "ff"));
}
