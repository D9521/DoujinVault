//! Integration tests for CBZ/ZIP, EPUB, CBR/RAR, PDF, and multi-format image decoding.

mod common;

use common::{build_minimal_rar4, make_solid_png, write_cbz};
use doujinvault_core::archive::open_book;
use doujinvault_core::cache::decode_and_prescale;
use doujinvault_core::db::Database;
use doujinvault_core::db::query::SearchQuery;
use doujinvault_core::error::ArchiveError;
use doujinvault_core::model::{BookFormat, LibraryScope, SortOrder};
use doujinvault_core::scanner::scan_library_roots;
use image::{ImageBuffer, ImageFormat, Rgba};
use std::io::Cursor;
use tempfile::TempDir;

#[test]
fn cbz_container_natural_sorts_and_filters_junk_entries() {
    let tmp = TempDir::new().unwrap();
    let cbz_path = tmp.path().join("sample.cbz");

    let red = make_solid_png(16, 16, [255, 0, 0, 255]);
    let green = make_solid_png(16, 16, [0, 255, 0, 255]);
    let blue = make_solid_png(16, 16, [0, 0, 255, 255]);

    write_cbz(
        &cbz_path,
        &[
            ("__MACOSX/._1.png", b"mac fork"),
            (".DS_Store", b"finder junk"),
            ("notes.txt", b"hello"),
            ("vector.svg", b"<svg/>"),
            ("10.png", &blue),
            ("1.png", &red),
            ("2.png", &green),
        ],
    );

    let mut book = open_book(&cbz_path).expect("open cbz");
    assert_eq!(book.format(), BookFormat::Cbz);
    assert_eq!(book.page_count(), 3);

    let p0 = decode_and_prescale(book.load_page(0, 0, 0).unwrap(), 0).unwrap();
    let p1 = decode_and_prescale(book.load_page(1, 0, 0).unwrap(), 0).unwrap();
    let p2 = decode_and_prescale(book.load_page(2, 0, 0).unwrap(), 0).unwrap();
    assert_eq!(&p0.rgba[0..4], &[255, 0, 0, 255]);
    assert_eq!(&p1.rgba[0..4], &[0, 255, 0, 255]);
    assert_eq!(&p2.rgba[0..4], &[0, 0, 255, 255]);
}

#[test]
fn epub_container_reads_opf_spine_metadata_and_handles_fallback() {
    let tmp = TempDir::new().unwrap();
    let epub_path = tmp.path().join("comic.epub");

    let img_a = make_solid_png(20, 30, [10, 20, 30, 255]);
    let img_b = make_solid_png(20, 30, [200, 150, 100, 255]);

    let container_xml = br#"<?xml version="1.0" encoding="UTF-8"?>
<container version="1.0" xmlns="urn:oasis:names:tc:opendocument:xmlns:container">
  <rootfiles>
    <rootfile full-path="OEBPS/content.opf" media-type="application/oebps-package+xml"/>
  </rootfiles>
</container>"#;

    let opf_xml = r#"<?xml version="1.0" encoding="UTF-8"?>
<package xmlns="http://www.idpf.org/2007/opf" version="3.0">
  <metadata xmlns:dc="http://purl.org/dc/elements/1.1/">
    <dc:title>EPUB 測試漫畫</dc:title>
    <dc:creator>測試作者</dc:creator>
    <dc:language>zh-TW</dc:language>
    <dc:subject>schoolgirl</dc:subject>
  </metadata>
  <manifest>
    <item id="p1" href="text/page_z.xhtml" media-type="application/xhtml+xml"/>
    <item id="p2" href="text/page_a.xhtml" media-type="application/xhtml+xml"/>
    <item id="img_a" href="images/01.png" media-type="image/png"/>
    <item id="img_b" href="images/02.png" media-type="image/png"/>
  </manifest>
  <spine>
    <itemref idref="p1"/>
    <itemref idref="p2"/>
  </spine>
</package>"#
        .as_bytes();

    let xhtml_1 = br#"<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml">
<body><img src="../images/02.png" alt="first in spine"/></body>
</html>"#;

    let xhtml_2 = br#"<?xml version="1.0" encoding="UTF-8"?>
<html xmlns="http://www.w3.org/1999/xhtml" xmlns:xlink="http://www.w3.org/1999/xlink">
<body><svg><image xlink:href="../images/01.png"/></svg></body>
</html>"#;

    write_cbz(
        &epub_path,
        &[
            ("META-INF/container.xml", container_xml),
            ("OEBPS/content.opf", opf_xml),
            ("OEBPS/text/page_z.xhtml", xhtml_1),
            ("OEBPS/text/page_a.xhtml", xhtml_2),
            ("OEBPS/images/01.png", &img_a),
            ("OEBPS/images/02.png", &img_b),
        ],
    );

    let mut book = open_book(&epub_path).expect("open valid epub");
    assert_eq!(book.format(), BookFormat::Epub);
    assert_eq!(book.page_count(), 2);

    let meta = book.embedded_metadata().expect("must extract OPF metadata");
    assert_eq!(meta.title.as_deref(), Some("EPUB 測試漫畫"));
    assert_eq!(meta.creators, vec!["測試作者"]);
    assert_eq!(meta.language.as_deref(), Some("zh-TW"));

    let p0 = decode_and_prescale(book.load_page(0, 0, 0).unwrap(), 0).unwrap();
    let p1 = decode_and_prescale(book.load_page(1, 0, 0).unwrap(), 0).unwrap();
    assert_eq!(&p0.rgba[0..4], &[200, 150, 100, 255]);
    assert_eq!(&p1.rgba[0..4], &[10, 20, 30, 255]);

    let broken_epub = tmp.path().join("fallback.epub");
    write_cbz(
        &broken_epub,
        &[("images/10.png", &img_b), ("images/2.png", &img_a)],
    );
    let mut fallback = open_book(&broken_epub).expect("fallback epub must still open");
    assert_eq!(fallback.page_count(), 2);
    let fp0 = decode_and_prescale(fallback.load_page(0, 0, 0).unwrap(), 0).unwrap();
    assert_eq!(&fp0.rgba[0..4], &[10, 20, 30, 255]);
}

#[test]
fn cbr_rar_container_decodes_real_rar4_and_rejects_corrupt_gracefully() {
    let tmp = TempDir::new().unwrap();
    let cbr_path = tmp.path().join("test_book.cbr");

    let p1 = make_solid_png(12, 12, [11, 22, 33, 255]);
    let p2 = make_solid_png(12, 12, [44, 55, 66, 255]);
    let p10 = make_solid_png(12, 12, [77, 88, 99, 255]);

    let rar_bytes = build_minimal_rar4(&[
        ("10.png", &p10),
        ("__MACOSX/._1.png", b"junk"),
        ("1.png", &p1),
        ("2.png", &p2),
    ]);
    std::fs::write(&cbr_path, rar_bytes).unwrap();

    let mut book = open_book(&cbr_path).expect("unrar must decode real RAR4 cbr");
    assert_eq!(book.format(), BookFormat::Cbr);
    assert_eq!(book.page_count(), 3);

    let d0 = decode_and_prescale(book.load_page(0, 0, 0).unwrap(), 0).unwrap();
    let d1 = decode_and_prescale(book.load_page(1, 0, 0).unwrap(), 0).unwrap();
    let d2 = decode_and_prescale(book.load_page(2, 0, 0).unwrap(), 0).unwrap();
    assert_eq!(&d0.rgba[0..4], &[11, 22, 33, 255]);
    assert_eq!(&d1.rgba[0..4], &[44, 55, 66, 255]);
    assert_eq!(&d2.rgba[0..4], &[77, 88, 99, 255]);

    let corrupt_path = tmp.path().join("broken.cbr");
    std::fs::write(&corrupt_path, b"NOT_A_RAR_FILE").unwrap();
    assert!(open_book(&corrupt_path).is_err());
}

#[test]
fn pdf_container_degrades_gracefully_without_pdfium_dll() {
    let tmp = TempDir::new().unwrap();
    let pdf_path = tmp.path().join("minimal.pdf");
    std::fs::write(&pdf_path, b"%PDF-1.4\n%%EOF\n").unwrap();

    let res = open_book(&pdf_path);
    if !doujinvault_core::archive::pdf::is_pdfium_available() {
        assert!(
            matches!(res, Err(ArchiveError::PdfiumNotAvailable { .. })),
            "missing pdfium.dll must return PdfiumNotAvailable without panic"
        );
    }
}

#[test]
fn archives_support_gif_bmp_tiff_decoding_and_preserve_cover_sha1() {
    let tmp = TempDir::new().unwrap();
    let cbz_path = tmp.path().join("multi_fmt.cbz");

    let encode_fmt = |color: [u8; 4], fmt: ImageFormat| -> Vec<u8> {
        let img = ImageBuffer::from_pixel(40, 60, Rgba(color));
        let mut buf = Cursor::new(Vec::new());
        img.write_to(&mut buf, fmt).expect("encode format");
        buf.into_inner()
    };

    let gif_bytes = encode_fmt([250, 40, 40, 255], ImageFormat::Gif);
    let bmp_bytes = encode_fmt([40, 250, 40, 255], ImageFormat::Bmp);
    let tiff_bytes = encode_fmt([40, 40, 250, 255], ImageFormat::Tiff);

    write_cbz(
        &cbz_path,
        &[
            ("01.gif", &gif_bytes),
            ("02.bmp", &bmp_bytes),
            ("03.tiff", &tiff_bytes),
            ("04.tif", &tiff_bytes),
        ],
    );

    let mut book = open_book(&cbz_path).expect("cbz with gif/bmp/tiff must open");
    assert_eq!(book.page_count(), 4);
    for idx in 0..4 {
        let decoded = decode_and_prescale(book.load_page(idx, 0, 0).unwrap(), 0)
            .expect("all formats must decode");
        assert_eq!((decoded.width, decoded.height), (40, 60));
    }

    let cbr_path = tmp.path().join("multi_fmt.cbr");
    let rar_bytes = build_minimal_rar4(&[("01.bmp", &bmp_bytes), ("02.tif", &tiff_bytes)]);
    std::fs::write(&cbr_path, rar_bytes).unwrap();
    let cbr = open_book(&cbr_path).expect("cbr with bmp/tif must open");
    assert_eq!(cbr.page_count(), 2);

    let thumbs_dir = tmp.path().join("thumbs");
    let mut db = Database::open_in_memory().unwrap();
    let report = scan_library_roots(
        &mut db,
        &[tmp.path().to_path_buf()],
        &thumbs_dir,
        None,
        None,
        None,
    )
    .expect("scan multi-format library");
    assert_eq!(report.added_or_updated, 2);

    let (books, total) = db
        .query_books(
            &SearchQuery::parse("", LibraryScope::All, SortOrder::ImportedDesc),
            10,
            0,
        )
        .unwrap();
    assert_eq!(total, 2);
    for b in books {
        let detail = db.get_book_detail(b.id).unwrap();
        assert_eq!(detail.cover_sha1.len(), 40);
        assert!(thumbs_dir.join(&detail.thumb_rel_path).is_file());
    }
}

#[test]
fn mislabeled_rar_as_cbz_and_zip_as_cbr_scan_display_sort_and_search_all_works() {
    use doujinvault_core::model::{MetadataStatus, TitleDisplayMode};

    let tmp = TempDir::new().unwrap();
    let lib_dir = tmp.path().join("library");
    let author_dir = lib_dir.join("黒ごま製造工場 (ごまゴリラ)");
    let thumbs_dir = tmp.path().join("thumbs");
    std::fs::create_dir_all(&author_dir).unwrap();

    let img_a = make_solid_png(24, 32, [210, 60, 80, 255]);
    let img_b = make_solid_png(24, 32, [60, 170, 220, 255]);

    // 2 genuine ZIP .cbz + 2 RAR archives disguised with .cbz extension
    let zip1 =
        author_dir.join("[黒ごま製造工場 (ごまゴリラ)] 尻穴便女 堕 (オリジナル) [中国翻訳].cbz");
    let zip2 = author_dir.join("[黒ごま製造工場 (ごまゴリラ)] 服従OL [中国翻訳].cbz");
    let rar_as_cbz1 = author_dir.join("[黒ごま製造工場 (ごまゴリラ)] 尻穴便女 [中国翻訳].cbz");
    let rar_as_cbz2 =
        author_dir.join("[黒ごま製造工場 (ごまゴリラ)] 尻穴便女 痒 [DL版][個人漢化].cbz");
    let zip_as_cbr = lib_dir.join("[OtherArtist] ZipInsideCbr.cbr");

    write_cbz(&zip1, &[("01.png", &img_a), ("02.png", &img_b)]);
    write_cbz(&zip2, &[("01.png", &img_b), ("02.png", &img_a)]);
    std::fs::write(&rar_as_cbz1, build_minimal_rar4(&[("01.png", &img_a)])).unwrap();
    std::fs::write(
        &rar_as_cbz2,
        build_minimal_rar4(&[("01.png", &img_b), ("02.png", &img_a)]),
    )
    .unwrap();
    write_cbz(&zip_as_cbr, &[("01.png", &img_a)]);

    let mut db = Database::open_in_memory().unwrap();
    let report = scan_library_roots(
        &mut db,
        std::slice::from_ref(&lib_dir),
        &thumbs_dir,
        None,
        None,
        None,
    )
    .expect("scan must succeed");

    assert_eq!(report.total_discovered, 5);
    assert_eq!(report.added_or_updated, 5);
    assert!(
        report.warnings.is_empty(),
        "unexpected warnings: {:?}",
        report.warnings
    );

    // Simulate online metadata overwriting `title` to English ("Fukujuu OL") on one work
    let (all_books, total_all) = db
        .query_books(
            &SearchQuery::parse("", LibraryScope::All, SortOrder::TitleAsc),
            20,
            0,
        )
        .unwrap();
    assert_eq!(total_all, 5);
    let ol_book = all_books
        .iter()
        .find(|b| b.raw_filename.contains("服従OL"))
        .expect("服従OL book present");
    db.apply_book_metadata(
        ol_book.id,
        Some("Fukujuu OL"),
        Some("[黒ごま製造工場 (ごまゴリラ)] 服従OL [中国翻訳] [無修正]"),
        Some("fukujuuol"),
        Some("中"),
        Some("https://nhentai.net/g/639524/"),
        MetadataStatus::Tier2,
        &[],
        false,
    )
    .unwrap();

    // Searching by full bracketed author name or partial author name must return all 4 works
    for query_text in [
        "[黒ごま製造工場 (ごまゴリラ)]",
        "黒ごま製造工場",
        "ごまゴリラ",
    ] {
        let q = SearchQuery::parse(query_text, LibraryScope::All, SortOrder::TitleAsc);
        let (hits, total) = db.query_books(&q, 20, 0).unwrap();
        assert_eq!(total, 4, "query `{query_text}` must return all 4 works");
        assert_eq!(hits.len(), 4);

        // OriginalFilename mode must display the original filename stem verbatim
        for h in &hits {
            let shown = h.display_title(TitleDisplayMode::OriginalFilename);
            assert!(
                shown.starts_with("[黒ごま製造工場 (ごまゴリラ)]"),
                "expected original filename display, got `{shown}`"
            );
            assert!(!shown.ends_with(".cbz"));
        }
    }

    // Detail display_titles in OriginalFilename mode keeps original filename as sole heading
    let ol_detail = db.get_book_detail(ol_book.id).unwrap();
    let (primary, secondary) = ol_detail.display_titles(TitleDisplayMode::OriginalFilename);
    assert_eq!(primary, "[黒ごま製造工場 (ごまゴリラ)] 服従OL [中国翻訳]");
    assert!(secondary.is_empty());
}
