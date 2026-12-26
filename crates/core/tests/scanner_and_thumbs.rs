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
