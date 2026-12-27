//! Integration tests for v1.1 core features (folder books, structured queries,
//! batch writes, bookmarks, per-book reader prefs, duplicates, cover page, double-page offset).

mod common;

use common::{make_solid_png, write_cbz};
use doujinvault_core::cache::compute_reader_page_layout_with_strip_width;
use doujinvault_core::db::Database;
use doujinvault_core::db::query::SearchQuery;
use doujinvault_core::model::{
    BookFormat, BookReaderPrefs, DuplicateReason, LibraryScope, ReadingDirection, SortDirection,
    SortOrder, TagInput, TagNamespace, ThumbQualityPreset, ViewMode, WindowGeometry,
};
use doujinvault_core::reader_nav::{
    compute_double_page_target_with_offset, should_show_double_spread_with_offset,
};
use doujinvault_core::scanner::{scan_dropped_paths, scan_library_roots, set_book_cover_page};
use tempfile::tempdir;

#[test]
fn scans_image_folder_books_and_sets_custom_cover_page() {
    let tmp = tempdir().unwrap();
    let root = tmp.path().join("library");
    let thumbs = tmp.path().join("thumbs");
    let folder_book = root.join("[ArtistA] Folder Manga [Chinese]");
    std::fs::create_dir_all(folder_book.join("nested_ignored")).unwrap();

    let red = make_solid_png(64, 96, [220, 40, 40, 255]);
    let blue = make_solid_png(64, 96, [40, 80, 220, 255]);
    let green = make_solid_png(64, 96, [40, 200, 80, 255]);

    std::fs::write(folder_book.join("1.png"), &red).unwrap();
    std::fs::write(folder_book.join("2.png"), &blue).unwrap();
    std::fs::write(folder_book.join("10.png"), &green).unwrap();
    std::fs::write(folder_book.join("nested_ignored").join("99.png"), &green).unwrap();

    let cbz_path = root.join("[ArtistA] Archive Manga [Chinese].cbz");
    write_cbz(&cbz_path, &[("01.png", &red), ("02.png", &blue)]);

    let mut db = Database::open_in_memory().unwrap();
    let report = scan_library_roots(
        &mut db,
        std::slice::from_ref(&root),
        &thumbs,
        None,
        None,
        None,
    )
    .unwrap();
    assert_eq!(report.total_discovered, 2);
    assert_eq!(report.added_or_updated, 2);

    // Second incremental scan skips both unchanged books (including Dir format).
    let report2 = scan_library_roots(&mut db, &[root], &thumbs, None, None, None).unwrap();
    assert_eq!(report2.skipped_unchanged, 2);
    assert_eq!(report2.added_or_updated, 0);

    // Filter specifically by format:dir
    let dir_q = SearchQuery::parse("format:dir", LibraryScope::All, SortOrder::ImportedDesc);
    let (dir_books, total) = db.query_books(&dir_q, 10, 0).unwrap();
    assert_eq!(total, 1);
    assert_eq!(dir_books[0].file_format, BookFormat::Dir);
    assert_eq!(dir_books[0].page_count, 3);

    // Set page 1 (blue) as the custom cover page.
    let old_thumb = dir_books[0].thumb_rel_path.clone();
    let new_thumb = set_book_cover_page(
        &db,
        dir_books[0].id,
        1,
        &thumbs,
        ThumbQualityPreset::StandardHd,
    )
    .unwrap();
    assert_ne!(old_thumb, new_thumb);
    let detail = db.get_book_detail(dir_books[0].id).unwrap();
    assert_eq!(detail.cover_page_index, 1);
    assert_eq!(detail.thumb_rel_path, new_thumb);
}

#[test]
fn supports_structured_queries_sort_dir_scoped_random_and_related_books() {
    let tmp = tempdir().unwrap();
    let thumbs = tmp.path().join("thumbs");
    let p1 = tmp.path().join("[Alpha] Work One [Chinese].cbz");
    let p2 = tmp.path().join("[Alpha] Work Two [Japanese].cbz");
    let p3 = tmp.path().join("[Beta] Work Three [Chinese].cbz");

    let img = make_solid_png(48, 64, [180, 120, 60, 255]);
    write_cbz(&p1, &[("1.png", &img), ("2.png", &img), ("3.png", &img)]);
    write_cbz(&p2, &[("1.png", &img), ("2.png", &img)]);
    write_cbz(&p3, &[("1.png", &img)]);

    let mut db = Database::open_in_memory().unwrap();
    let (rep, first_id) = scan_dropped_paths(
        &mut db,
        &[p1, p2, p3],
        &thumbs,
        ThumbQualityPreset::StandardHd,
        None,
    )
    .unwrap();
    assert_eq!(rep.added_or_updated, 3);
    assert!(first_id.is_some());

    let all_q = SearchQuery::parse_with_dir(
        "",
        LibraryScope::All,
        SortOrder::PageCountDesc,
        SortDirection::Asc,
    );
    let (asc_books, total) = db.query_books(&all_q, 10, 0).unwrap();
    assert_eq!(total, 3);
    assert_eq!(asc_books[0].page_count, 1);
    assert_eq!(asc_books[2].page_count, 3);

    let b1 = asc_books[2].id; // 3 pages
    let b2 = asc_books[1].id; // 2 pages
    let b3 = asc_books[0].id; // 1 page

    db.set_book_rating(b1, 5).unwrap();
    db.set_book_rating(b2, 3).unwrap();
    db.update_read_progress(b1, 2).unwrap(); // finished (page 2 of 3)
    db.update_read_progress(b2, 0).unwrap(); // reading (page 0 of 2)

    let finished_q = SearchQuery::parse(
        "status:finished rating:>=4",
        LibraryScope::All,
        SortOrder::ImportedDesc,
    );
    let (res, _) = db.query_books(&finished_q, 10, 0).unwrap();
    assert_eq!(res.len(), 1);
    assert_eq!(res[0].id, b1);

    let unread_q = SearchQuery::parse("status:unread", LibraryScope::All, SortOrder::ImportedDesc);
    let (unread, _) = db.query_books(&unread_q, 10, 0).unwrap();
    assert_eq!(unread.len(), 1);
    assert_eq!(unread[0].id, b3);

    let scoped_rand = db.get_random_book_id_for_query(&unread_q).unwrap();
    assert_eq!(scoped_rand, Some(b3));

    // Related books: b1 and b2 share artist "alpha"
    let related = db.list_related_books(b1, 5).unwrap();
    assert_eq!(related.len(), 1);
    assert_eq!(related[0].id, b2);
}

#[test]
fn handles_batch_mutations_bookmarks_prefs_duplicates_and_window_geometry() {
    let tmp = tempdir().unwrap();
    let thumbs = tmp.path().join("thumbs");
    let img = make_solid_png(48, 64, [20, 140, 210, 255]);
    let p1 = tmp.path().join("[ArtistX] Same Cover 1.cbz");
    let p2 = tmp.path().join("[ArtistX] Same Cover 2.cbz");
    write_cbz(&p1, &[("1.png", &img), ("2.png", &img)]);
    write_cbz(&p2, &[("1.png", &img), ("2.png", &img)]);

    let mut db = Database::open_in_memory().unwrap();
    scan_dropped_paths(
        &mut db,
        &[p1, p2],
        &thumbs,
        ThumbQualityPreset::StandardHd,
        None,
    )
    .unwrap();
    let (books, _) = db
        .query_books(
            &SearchQuery::parse("", LibraryScope::All, SortOrder::ImportedDesc),
            10,
            0,
        )
        .unwrap();
    let ids: Vec<i64> = books.iter().map(|b| b.id).collect();
    assert_eq!(ids.len(), 2);

    // Duplicates by exact cover SHA-1
    let dups = db.find_duplicate_groups().unwrap();
    assert_eq!(dups.len(), 1);
    assert_eq!(dups[0].reason, DuplicateReason::ExactCoverSha1);
    assert_eq!(dups[0].books.len(), 2);

    // Batch collection, rating, and tags
    let col_id = db.create_collection("精選合集").unwrap();
    assert_eq!(db.batch_add_books_to_collection(col_id, &ids).unwrap(), 2);
    assert_eq!(db.batch_set_books_rating(&ids, 4).unwrap(), 2);
    db.batch_add_tags_to_books(&ids, &[TagInput::new(TagNamespace::Female, "glasses")])
        .unwrap();
    assert_eq!(
        db.batch_remove_tag_from_books(&ids, TagNamespace::Female, "glasses")
            .unwrap(),
        2
    );

    // Bookmarks & per-book reader prefs
    let bid = ids[0];
    assert!(db.toggle_book_bookmark(bid, 5, "精彩頁").unwrap());
    let bms = db.list_book_bookmarks(bid).unwrap();
    assert_eq!(bms.len(), 1);
    assert_eq!(bms[0].page_index, 5);
    assert!(!db.toggle_book_bookmark(bid, 5, "").unwrap());
    assert!(db.list_book_bookmarks(bid).unwrap().is_empty());

    let prefs = BookReaderPrefs {
        view_mode: Some(ViewMode::DoublePageRtl),
        reading_direction: Some(ReadingDirection::Ltr),
        double_page_offset: 1,
        double_page_single_cover: Some(true),
        strip_width_px: Some(1400),
    };
    db.save_book_reader_prefs(bid, &prefs).unwrap();
    assert_eq!(db.load_book_reader_prefs(bid).unwrap(), prefs);

    // Window geometry round-trip
    let geom = WindowGeometry {
        x: 120,
        y: 80,
        width: 1440,
        height: 900,
        maximized: false,
    };
    db.save_window_geometry(&geom).unwrap();
    assert_eq!(db.load_window_geometry().unwrap(), Some(geom));
}

#[test]
fn double_page_offset_and_zoom_layout_math_behave_consistently() {
    // single_cover=true, offset=1 => solo prefix is pages 0 and 1, pairs start at (2,3)
    assert!(!should_show_double_spread_with_offset(
        0, 10, false, true, 1
    ));
    assert!(!should_show_double_spread_with_offset(
        1, 10, false, true, 1
    ));
    assert!(should_show_double_spread_with_offset(2, 10, false, true, 1));
    assert_eq!(
        compute_double_page_target_with_offset(0, 10, false, true, 1, true),
        1
    );
    assert_eq!(
        compute_double_page_target_with_offset(1, 10, false, true, 1, true),
        2
    );
    assert_eq!(
        compute_double_page_target_with_offset(2, 10, false, true, 1, true),
        4
    );
    assert_eq!(
        compute_double_page_target_with_offset(2, 10, false, true, 1, false),
        1
    );

    // DoublePageRtl zoom unlocks scaling above 1.0
    let z1 = compute_reader_page_layout_with_strip_width(
        800,
        1200,
        1400.0,
        900.0,
        1.0,
        ViewMode::DoublePageRtl,
        1.0,
        true,
        1100,
    );
    let z2 = compute_reader_page_layout_with_strip_width(
        800,
        1200,
        1400.0,
        900.0,
        1.0,
        ViewMode::DoublePageRtl,
        1.5,
        true,
        1100,
    );
    assert!(z2.logical_w > z1.logical_w * 1.4);

    // VerticalStrip respects custom strip_width_px
    let narrow = compute_reader_page_layout_with_strip_width(
        1000,
        1500,
        1800.0,
        900.0,
        1.0,
        ViewMode::VerticalStrip,
        1.0,
        false,
        800,
    );
    let wide = compute_reader_page_layout_with_strip_width(
        1000,
        1500,
        1800.0,
        900.0,
        1.0,
        ViewMode::VerticalStrip,
        1.0,
        false,
        1500,
    );
    assert!((narrow.logical_w - 800.0).abs() < 1.0);
    assert!((wide.logical_w - 1500.0).abs() < 1.0);
}
