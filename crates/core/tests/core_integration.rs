//! End-to-end integration tests and 20,000-book SQLite query benchmark for `doujinvault-core`.

use doujinvault_core::archive::open_book;
use doujinvault_core::cache::{
    DecodedImage, PageCache, ReaderRenderConfig, compute_prescale_width, decode_and_prescale,
    decode_and_render_page,
};
use doujinvault_core::db::Database;
use doujinvault_core::db::query::SearchQuery;
use doujinvault_core::error::ArchiveError;
use doujinvault_core::metadata::eh_translation::parse_eh_translation_json;
use doujinvault_core::metadata::offline_db::run_offline_batch_match;
use doujinvault_core::model::{
    AppSettings, BatchIntervalPreset, BookFormat, CardDensity, CoverFit, EdgeSensitivity,
    LibraryScope, ProxyMode, ReaderResizeFilter, ReaderSharpenLevel, ReadingDirection,
    RendererBackend, SortOrder, TagNamespace, TaxonomyCategory, TaxonomySort, ThumbQualityPreset,
    TitleDisplayMode, ViewMode,
};
use doujinvault_core::scanner::{
    batch_rename_zip_to_cbz, cleanup_orphan_thumbnails, compute_thumb_cache_stats,
    rebuild_thumbnails, scan_library_roots, scan_library_roots_with_quality,
};
use image::{ImageBuffer, ImageFormat, Rgba};
use rusqlite::{Connection, params};
use std::io::{Cursor, Write};
use std::path::Path;
use std::time::Instant;
use tempfile::TempDir;
use zip::CompressionMethod;
use zip::write::SimpleFileOptions;

/// Encode a tiny solid-color PNG with distinct RGBA marker color so tests can verify page order.
fn make_solid_png(width: u32, height: u32, color: [u8; 4]) -> Vec<u8> {
    let img = ImageBuffer::from_pixel(width, height, Rgba(color));
    let mut buf = Cursor::new(Vec::new());
    img.write_to(&mut buf, ImageFormat::Png)
        .expect("PNG encode must succeed");
    buf.into_inner()
}

/// Encode a minimal uncompressed RAR4 archive (method 0x30 = Store) in pure Rust
/// so `unrar` C++ decoding can be integration-tested without external `rar.exe`.
fn build_minimal_rar4(files: &[(&str, &[u8])]) -> Vec<u8> {
    fn crc32(data: &[u8]) -> u32 {
        let mut crc = 0xFFFF_FFFFu32;
        for &byte in data {
            crc ^= u32::from(byte);
            for _ in 0..8 {
                let mask = (crc & 1).wrapping_neg();
                crc = (crc >> 1) ^ (0xEDB8_8320 & mask);
            }
        }
        !crc
    }

    let mut out = Vec::new();
    // 1. RAR4 signature marker block
    out.extend_from_slice(&[0x52, 0x61, 0x72, 0x21, 0x1A, 0x07, 0x00]);

    // 2. Main archive header (type 0x73, size 13)
    let mut main_body = Vec::new();
    main_body.push(0x73u8); // HEAD_TYPE = MAIN_HEAD
    main_body.extend_from_slice(&0x0000u16.to_le_bytes()); // HEAD_FLAGS (non-solid)
    main_body.extend_from_slice(&13u16.to_le_bytes()); // HEAD_SIZE
    main_body.extend_from_slice(&0u16.to_le_bytes()); // reserved1
    main_body.extend_from_slice(&0u32.to_le_bytes()); // reserved2
    let main_crc = (crc32(&main_body) & 0xFFFF) as u16;
    out.extend_from_slice(&main_crc.to_le_bytes());
    out.extend_from_slice(&main_body);

    // 3. File headers (type 0x74, stored uncompressed)
    for (name, data) in files {
        let name_bytes = name.as_bytes();
        let head_size = (32 + name_bytes.len()) as u16;
        let data_crc = crc32(data);
        let data_len = data.len() as u32;

        let mut fh = Vec::new();
        fh.push(0x74u8); // HEAD_TYPE = FILE_HEAD
        fh.extend_from_slice(&0x8000u16.to_le_bytes()); // HEAD_FLAGS (LHD_LONG_BLOCK)
        fh.extend_from_slice(&head_size.to_le_bytes()); // HEAD_SIZE
        fh.extend_from_slice(&data_len.to_le_bytes()); // PACK_SIZE
        fh.extend_from_slice(&data_len.to_le_bytes()); // UNP_SIZE
        fh.push(0x02u8); // HOST_OS = Win32
        fh.extend_from_slice(&data_crc.to_le_bytes()); // FILE_CRC
        fh.extend_from_slice(&0u32.to_le_bytes()); // FTIME
        fh.push(20u8); // UNP_VER (2.0)
        fh.push(0x30u8); // METHOD = Store
        fh.extend_from_slice(&(name_bytes.len() as u16).to_le_bytes()); // NAME_SIZE
        fh.extend_from_slice(&0x20u32.to_le_bytes()); // ATTR
        fh.extend_from_slice(name_bytes); // FILE_NAME

        let fh_crc = (crc32(&fh) & 0xFFFF) as u16;
        out.extend_from_slice(&fh_crc.to_le_bytes());
        out.extend_from_slice(&fh);
        out.extend_from_slice(data);
    }

    // 4. End-of-archive block (type 0x7B, size 7)
    let end_body = [0x7Bu8, 0x00, 0x40, 0x07, 0x00];
    let end_crc = (crc32(&end_body) & 0xFFFF) as u16;
    out.extend_from_slice(&end_crc.to_le_bytes());
    out.extend_from_slice(&end_body);

    out
}

fn write_cbz(path: &Path, entries: &[(&str, &[u8])]) {
    let file = std::fs::File::create(path).expect("create cbz");
    let mut zip = zip::ZipWriter::new(file);
    let opts = SimpleFileOptions::default().compression_method(CompressionMethod::Stored);
    for (name, data) in entries {
        zip.start_file(*name, opts).expect("start file");
        zip.write_all(data).expect("write data");
    }
    zip.finish().expect("finish zip");
}

#[test]
fn cbz_container_natural_sorts_and_filters_junk_entries() {
    let tmp = TempDir::new().unwrap();
    let cbz_path = tmp.path().join("sample.cbz");

    let red = make_solid_png(16, 16, [255, 0, 0, 255]); // page 1 -> "1.png"
    let green = make_solid_png(16, 16, [0, 255, 0, 255]); // page 2 -> "2.png"
    let blue = make_solid_png(16, 16, [0, 0, 255, 255]); // page 3 -> "10.png"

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

    // Verify natural order: 1.png (red) -> 2.png (green) -> 10.png (blue)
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

    // Spine explicitly orders page_z BEFORE page_a to prove spine order takes precedence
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

    // Page 0 must be img_b ([200, 150, 100, 255]) per spine order!
    let p0 = decode_and_prescale(book.load_page(0, 0, 0).unwrap(), 0).unwrap();
    let p1 = decode_and_prescale(book.load_page(1, 0, 0).unwrap(), 0).unwrap();
    assert_eq!(&p0.rgba[0..4], &[200, 150, 100, 255]);
    assert_eq!(&p1.rgba[0..4], &[10, 20, 30, 255]);

    // Malformed EPUB without container.xml falls back to natural-sorted images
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

    // Corrupt CBR returns error without panicking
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
fn scanner_incremental_scan_offline_match_and_zip_to_cbz_rename() {
    let tmp = TempDir::new().unwrap();
    let lib_dir = tmp.path().join("library");
    let thumbs_dir = tmp.path().join("thumbs");
    std::fs::create_dir_all(&lib_dir).unwrap();

    let cover = make_solid_png(120, 160, [224, 72, 104, 255]);
    let page2 = make_solid_png(120, 160, [64, 128, 255, 255]);

    // 1. A .zip book (for testing explicit .zip -> .cbz batch rename)
    let zip_book = lib_dir.join("(C103) [StarClub (Hoshino)] Moonlight Story (Blue Archive) [漢化].zip");
    write_cbz(&zip_book, &[("01.png", &cover), ("02.png", &page2)]);

    // 2. A .pdf file (should produce graceful warning when pdfium.dll is absent)
    std::fs::write(lib_dir.join("missing_dll_test.pdf"), b"%PDF-1.4\n%%EOF\n").unwrap();

    let mut db = Database::open_in_memory().unwrap();
    let report1 = scan_library_roots(&mut db, std::slice::from_ref(&lib_dir), &thumbs_dir, None, None, None)
        .expect("first scan should succeed");
    assert_eq!(report1.added_or_updated, 1);
    assert_eq!(report1.skipped_unchanged, 0);

    // Second scan must skip unchanged book with 0 re-decoding
    let report2 = scan_library_roots(&mut db, std::slice::from_ref(&lib_dir), &thumbs_dir, None, None, None)
        .expect("second scan should succeed");
    assert_eq!(report2.added_or_updated, 0);
    assert_eq!(report2.skipped_unchanged, 1);

    // Create mock offline E-Hentai api_dump.sqlite and verify Tier 1 batch match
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
            3i64, // within ±3 page tolerance of 2 pages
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

    // Verify Chinese tag query works seamlessly
    let q = SearchQuery::parse("female:眼鏡 artist:hoshino", LibraryScope::All, SortOrder::ImportedDesc);
    let (hits, total) = db.query_books(&q, 50, 0).unwrap();
    assert_eq!(total, 1);
    assert_eq!(hits[0].file_format, BookFormat::Zip);

    // Trigger explicit `.zip` -> `.cbz` batch rename
    let rename_res = batch_rename_zip_to_cbz(&db).unwrap();
    assert_eq!(rename_res.renamed, 1);
    assert!(zip_book.with_extension("cbz").is_file());
    assert!(!zip_book.exists());

    let detail = db.get_book_detail(hits[0].id).unwrap();
    assert_eq!(detail.file_format, BookFormat::Cbz);
    assert!(detail.file_path.ends_with(".cbz"));
    assert!(detail.tags.iter().any(|t| t.namespace == TagNamespace::Female && t.name_zh == "眼鏡"));
}

#[test]
fn benchmark_20000_books_sqlite_tag_filter_under_30ms() {
    let db = Database::open_in_memory().unwrap();
    let conn = db.connection();

    // Seed 20,000 books + 80 tags + ~80,000 book_tags inside a single transaction
    let seed_start = Instant::now();
    conn.execute_batch("BEGIN IMMEDIATE;").unwrap();
    {
        let mut ins_tag =
            conn.prepare("INSERT INTO tags (namespace, name, name_zh) VALUES (?1, ?2, ?3)")
                .unwrap();
        for i in 0..30 {
            ins_tag
                .execute(params!["artist", format!("artist_{i:03}"), ""])
                .unwrap();
        }
        let female_tags = [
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
        ];
        for (en, zh) in female_tags {
            ins_tag.execute(params!["female", en, zh]).unwrap();
        }
        ins_tag.execute(params!["male", "yaoi", "耽美"]).unwrap();
        ins_tag.execute(params!["male", "sole male", "單男"]).unwrap();
        ins_tag.execute(params!["language", "chinese", "中文"]).unwrap();
        ins_tag.execute(params!["language", "japanese", "日文"]).unwrap();

        let mut ins_book = conn
            .prepare(
                "INSERT INTO books (
                    file_path, file_format, file_size, mtime_secs, raw_filename,
                    title, title_jp, title_norm, page_count, cover_sha1,
                    thumb_rel_path, language_badge, rating, metadata_status, imported_at, updated_at
                 ) VALUES (?1, 'cbz', 10485760, 1700000000, ?2, ?3, '', ?4, ?5, '', '', '中', ?6, 'tier1', ?7, ?7)",
            )
            .unwrap();
        let mut ins_link = conn
            .prepare("INSERT OR IGNORE INTO book_tags (book_id, tag_id) VALUES (?1, ?2)")
            .unwrap();

        for idx in 1..=20_000_i64 {
            let title = if idx % 200 == 0 {
                format!("純愛夏日時光 Vol.{idx}")
            } else {
                format!("Doujin Archive Volume #{idx:05}")
            };
            let path = format!(r"D:\Books\book_{idx:05}.cbz");
            let fname = format!("book_{idx:05}.cbz");
            let norm = format!("doujinarchivevolume{idx}");
            ins_book
                .execute(params![
                    path,
                    fname,
                    title,
                    norm,
                    20 + (idx % 80),
                    idx % 6,
                    1_700_000_000 + idx
                ])
                .unwrap();

            // Tag IDs: 1..=30 artists, 31..=40 female, 41=male:yaoi, 42=male:sole male, 43=chinese, 44=japanese
            let artist_id = 1 + (idx % 30);
            let female_1 = 31 + (idx % 10);
            let female_2 = 31 + ((idx / 3) % 10);
            let lang_id = if idx % 2 == 0 { 43 } else { 44 };
            ins_link.execute(params![idx, artist_id]).unwrap();
            ins_link.execute(params![idx, female_1]).unwrap();
            ins_link.execute(params![idx, female_2]).unwrap();
            ins_link.execute(params![idx, lang_id]).unwrap();
            if idx % 7 == 0 {
                ins_link.execute(params![idx, 41i64]).unwrap(); // male:yaoi
            }
        }
    }
    conn.execute_batch("COMMIT;").unwrap();
    let seed_ms = seed_start.elapsed().as_secs_f64() * 1000.0;

    // Warm page cache once, then measure representative multi-tag + exclusion query
    // artist_000 => idx % 30 == 0 (even -> chinese, % 10 == 0 -> glasses, 6/7 not yaoi => ~571 hits)
    let q = SearchQuery::parse(
        "female:眼鏡 artist:artist_000 -male:yaoi language:中文",
        LibraryScope::All,
        SortOrder::ImportedDesc,
    );
    let _ = db.query_books(&q, 60, 0).unwrap();

    let t0 = Instant::now();
    let (rows, total) = db.query_books(&q, 60, 0).unwrap();
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;

    // Also measure short 2-char CJK fallback query
    let q_cjk = SearchQuery::parse("純愛", LibraryScope::All, SortOrder::ImportedDesc);
    let t1 = Instant::now();
    let (_cjk_rows, cjk_total) = db.query_books(&q_cjk, 60, 0).unwrap();
    let cjk_ms = t1.elapsed().as_secs_f64() * 1000.0;

    println!(
        "[BENCH 20k] seed={seed_ms:.1}ms | multi-tag+exclude={elapsed_ms:.2}ms (total={total}, page={}) | 2-char CJK={cjk_ms:.2}ms (total={cjk_total})",
        rows.len()
    );

    assert!(total > 0, "multi-tag query should match seeded books");
    assert_eq!(cjk_total, 100, "20000 / 200 = 100 CJK books");
    assert!(
        elapsed_ms < 30.0,
        "20k multi-tag query took {elapsed_ms:.2}ms, exceeding 30ms hard budget!"
    );
}

#[test]
fn page_cache_stays_bounded_across_200_high_res_prescaled_pages_and_clears_to_zero() {
    let cap_bytes = 256 * 1024 * 1024;
    let mut cache = PageCache::new(cap_bytes);
    let target_w = compute_prescale_width(1280, 1.0, 1.0); // 1600px

    // Simulate 200 pages of 1600x2240 (~14.3 MB RGBA each)
    let page_w = target_w;
    let page_h = 2240u32;
    let mut peak_bytes = 0usize;

    for idx in 0..200_usize {
        let img = DecodedImage::from_rgba(page_w, page_h, vec![0u8; (page_w * page_h * 4) as usize]);
        cache.insert(idx, img, Some(idx));
        peak_bytes = peak_bytes.max(cache.current_bytes());
        assert!(
            cache.current_bytes() <= cap_bytes,
            "PageCache exceeded cap at page {idx}: {} > {}",
            cache.current_bytes(),
            cap_bytes
        );
    }

    assert!(peak_bytes > 200 * 1024 * 1024 && peak_bytes <= cap_bytes);
    cache.clear();
    assert_eq!(cache.current_bytes(), 0);
    assert!(cache.is_empty());
}

#[test]
fn taxonomy_directory_custom_sources_and_not_found_workflow() {
    let mut db = Database::open_in_memory().unwrap();
    db.seed_benchmark_library(120).unwrap();

    // 1. nhentai-style taxonomy directory queries cleanly separate namespaces
    let artists = db
        .list_taxonomy_tags(TaxonomyCategory::Artists, "", TaxonomySort::Popular, 50)
        .unwrap();
    assert_eq!(artists.len(), 30);
    assert!(artists.iter().all(|t| t.namespace == TagNamespace::Artist));

    let tags_zh = db
        .list_taxonomy_tags(TaxonomyCategory::Tags, "眼鏡", TaxonomySort::Popular, 50)
        .unwrap();
    assert_eq!(tags_zh.len(), 1);
    assert_eq!(tags_zh[0].name, "glasses");
    assert!(tags_zh[0].book_count > 0);

    let langs = db
        .list_taxonomy_tags(TaxonomyCategory::Languages, "", TaxonomySort::Alpha, 50)
        .unwrap();
    assert_eq!(langs.len(), 2);

    // 2. Book detail returns real per-tag book_count for nhentai two-tone pills
    let detail = db.get_book_detail(1).unwrap();
    assert!(detail.tags.iter().all(|t| t.book_count > 0));

    // 3. Mark book as not-found on nhentai -> shows up in NotFoundOnNhentai scope
    db.mark_book_nh_not_found(1, true).unwrap();
    let stats = db.get_stats().unwrap();
    assert_eq!(stats.not_found_books, 1);
    let nf_q = SearchQuery::parse("", LibraryScope::NotFoundOnNhentai, SortOrder::ImportedDesc);
    let (nf_books, nf_total) = db.query_books(&nf_q, 50, 0).unwrap();
    assert_eq!(nf_total, 1);
    assert_eq!(nf_books[0].id, 1);

    // 4. Custom third-party metadata source CRUD + nhentai_api_key persistence
    let sid = db
        .add_custom_meta_source(
            "MyMirror",
            "https://mirror.example/api/search?q={query}",
            "secret_key_123",
        )
        .unwrap();
    let sources = db.list_custom_meta_sources().unwrap();
    assert_eq!(sources.len(), 1);
    assert_eq!(sources[0].name, "MyMirror");
    db.delete_custom_meta_source(sid).unwrap();
    assert!(db.list_custom_meta_sources().unwrap().is_empty());

    let cfg = AppSettings {
        nhentai_api_key: "nh_test_api_key".to_string(),
        ..Default::default()
    };
    db.save_settings(&cfg).unwrap();
    let loaded = db.load_settings().unwrap();
    assert_eq!(loaded.nhentai_api_key, "nh_test_api_key");
}

#[test]
fn sqlite_sets_busy_timeout_and_unmatched_list_skips_nh_not_found() {
    let mut db = Database::open_in_memory().unwrap();
    let busy_timeout: i64 = db
        .connection()
        .query_row("PRAGMA busy_timeout;", [], |r| r.get(0))
        .unwrap();
    assert_eq!(busy_timeout, 5000);

    let make_book = |path: &str, title: &str| doujinvault_core::db::NewBookRecord {
        file_path: path.to_string(),
        file_format: BookFormat::Cbz,
        file_size: 1024,
        mtime_secs: 1_700_000_000,
        raw_filename: format!("{title}.cbz"),
        title: title.to_string(),
        title_jp: String::new(),
        title_norm: title.to_ascii_lowercase(),
        page_count: 20,
        cover_sha1: String::new(),
        thumb_rel_path: String::new(),
        language_badge: String::new(),
        metadata_status: doujinvault_core::model::MetadataStatus::Tier0,
        source_url: String::new(),
        tags: Vec::new(),
    };

    let id1 = db.upsert_book(&make_book(r"D:\b1.cbz", "BookOne")).unwrap();
    let id2 = db.upsert_book(&make_book(r"D:\b2.cbz", "BookTwo")).unwrap();
    assert_eq!(db.list_unmatched_books().unwrap().len(), 2);

    db.mark_book_nh_not_found(id1, true).unwrap();

    // Online batch matcher skips books already marked nh_not_found = 1
    let online_unmatched = db.list_unmatched_books().unwrap();
    assert_eq!(online_unmatched.len(), 1);
    assert_eq!(online_unmatched[0].id, id2);

    // Stats report accurate pending_unmatched_books vs total unmatched_books vs not_found_books
    let stats = db.get_stats().unwrap();
    assert_eq!(stats.unmatched_books, 2);
    assert_eq!(stats.pending_unmatched_books, 1);
    assert_eq!(stats.not_found_books, 1);

    // E-Hentai fallback batch matcher sees only nh_not_found = 1 books
    let not_found_list = db.list_nh_not_found_books().unwrap();
    assert_eq!(not_found_list.len(), 1);
    assert_eq!(not_found_list[0].id, id1);

    // Offline dump matcher still sees all unmatched books
    assert_eq!(
        db.list_unmatched_books_including_not_found().unwrap().len(),
        2
    );
}

#[test]
fn proxy_mode_settings_persist_and_migrate_legacy_proxy_url() {
    use doujinvault_core::model::ProxyMode;

    // 1. Fresh DB defaults to System proxy mode
    let mut db = Database::open_in_memory().unwrap();
    let initial = db.load_settings().unwrap();
    assert_eq!(initial.proxy_mode, ProxyMode::System);
    assert!(initial.proxy_url.is_empty());

    // 2. Round-trip Direct and Custom modes
    for (mode, url) in [
        (ProxyMode::Direct, ""),
        (ProxyMode::Custom, "socks5://127.0.0.1:7897"),
        (ProxyMode::System, "socks5://127.0.0.1:7897"),
    ] {
        let cfg = AppSettings {
            proxy_mode: mode,
            proxy_url: url.to_string(),
            ..Default::default()
        };
        db.save_settings(&cfg).unwrap();
        let loaded = db.load_settings().unwrap();
        assert_eq!(loaded.proxy_mode, mode);
        assert_eq!(loaded.proxy_url, url);
    }

    // 3. Legacy DB migration: proxy_url exists without proxy_mode -> auto-resolves to Custom
    let legacy_db = Database::open_in_memory().unwrap();
    legacy_db
        .connection()
        .execute(
            "INSERT INTO app_settings (key, value) VALUES ('proxy_url', 'http://127.0.0.1:7890')",
            [],
        )
        .unwrap();
    let migrated = legacy_db.load_settings().unwrap();
    assert_eq!(migrated.proxy_mode, ProxyMode::Custom);
    assert_eq!(migrated.proxy_url, "http://127.0.0.1:7890");
}

#[test]
fn new_settings_persist_and_backward_compat_with_legacy_db() {
    // 1. Legacy DB containing only a subset of old keys loads safely with all new defaults
    let legacy_db = Database::open_in_memory().unwrap();
    legacy_db
        .connection()
        .execute_batch(
            "INSERT INTO app_settings (key, value) VALUES
                ('default_view_mode', 'fit_height'),
                ('reading_direction', 'ltr'),
                ('page_cache_mb', '512');",
        )
        .unwrap();
    let loaded_legacy = legacy_db.load_settings().unwrap();
    assert_eq!(loaded_legacy.default_view_mode, ViewMode::FitHeight);
    assert_eq!(loaded_legacy.reading_direction, ReadingDirection::Ltr);
    assert_eq!(loaded_legacy.page_cache_mb, 512);
    assert!(!loaded_legacy.auto_scan_on_startup);
    assert_eq!(loaded_legacy.card_density, CardDensity::Standard);
    assert_eq!(loaded_legacy.cover_fit, CoverFit::Cover);
    assert_eq!(loaded_legacy.default_sort_order, SortOrder::ImportedDesc);
    assert_eq!(loaded_legacy.title_display_mode, TitleDisplayMode::Standard);
    assert_eq!(loaded_legacy.thumb_quality, ThumbQualityPreset::StandardHd);
    assert_eq!(loaded_legacy.edge_sensitivity, EdgeSensitivity::Standard);
    assert!(loaded_legacy.double_page_single_cover);
    assert_eq!(loaded_legacy.preload_pages, 2);
    assert_eq!(
        loaded_legacy.batch_interval_preset,
        BatchIntervalPreset::Standard
    );
    assert!(loaded_legacy.auto_fallback_ehentai);
    assert_eq!(
        loaded_legacy.reader_resize_filter,
        ReaderResizeFilter::Lanczos3
    );
    assert!(loaded_legacy.reader_upscale_small_pages);
    assert_eq!(loaded_legacy.reader_sharpen, ReaderSharpenLevel::Off);
    assert_eq!(loaded_legacy.renderer_backend, RendererBackend::Software);
    assert_eq!(
        RendererBackend::Software.slint_backend_env(),
        "winit-software"
    );
    assert_eq!(RendererBackend::Gpu.slint_backend_env(), "winit-femtovg");

    // 2. Round-trip every single new & updated setting
    let mut db = Database::open_in_memory().unwrap();
    let custom = AppSettings {
        auto_scan_on_startup: true,
        card_density: CardDensity::Spacious,
        cover_fit: CoverFit::Contain,
        default_sort_order: SortOrder::RatingDesc,
        title_display_mode: TitleDisplayMode::PreferJapanese,
        thumb_quality: ThumbQualityPreset::UltraHd,
        default_view_mode: ViewMode::DoublePageRtl,
        reading_direction: ReadingDirection::Ltr,
        edge_sensitivity: EdgeSensitivity::Disabled,
        double_page_single_cover: false,
        page_cache_mb: 1024,
        preload_pages: 4,
        reader_resize_filter: ReaderResizeFilter::Mitchell,
        reader_upscale_small_pages: false,
        reader_sharpen: ReaderSharpenLevel::Medium,
        renderer_backend: RendererBackend::Gpu,
        offline_db_path: r"D:\meta\api_dump.sqlite".to_string(),
        eh_translation_path: r"D:\meta\db.text.json".to_string(),
        nhentai_api_key: "nh_live_test_key".to_string(),
        proxy_mode: ProxyMode::Direct,
        proxy_url: String::new(),
        batch_interval_preset: BatchIntervalPreset::Conservative,
        auto_fallback_ehentai: false,
    };
    db.save_settings(&custom).unwrap();
    let roundtrip = db.load_settings().unwrap();
    assert_eq!(roundtrip, custom);
    assert_eq!(roundtrip.clamped_cache_bytes(), 1024 * 1024 * 1024);
    assert_eq!(roundtrip.clamped_preload_pages(), 4);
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

    // Also verify CBR with BMP/TIFF + full scanner flow preserves exact cover SHA-1
    let cbr_path = tmp.path().join("multi_fmt.cbr");
    let rar_bytes = build_minimal_rar4(&[("01.bmp", &bmp_bytes), ("02.tif", &tiff_bytes)]);
    std::fs::write(&cbr_path, rar_bytes).unwrap();
    let cbr = open_book(&cbr_path).expect("cbr with bmp/tif must open");
    assert_eq!(cbr.page_count(), 2);

    let thumbs_dir = tmp.path().join("thumbs");
    let mut db = Database::open_in_memory().unwrap();
    let report = scan_library_roots(&mut db, &[tmp.path().to_path_buf()], &thumbs_dir, None, None, None)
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
fn rebuild_thumbnails_upgrades_resolution_and_cleanup_removes_orphans() {
    use std::sync::Arc;
    use std::sync::atomic::AtomicBool;

    let tmp = TempDir::new().unwrap();
    let lib_dir = tmp.path().join("lib");
    let thumbs_dir = tmp.path().join("thumbs");
    std::fs::create_dir_all(&lib_dir).unwrap();

    // High-res 1000x1400 cover so Compact(360) vs UltraHd(720) produces clearly different widths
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

    // Rebuild existing library to UltraHd (720px / Q92) without rebuilding DB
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

    // Pre-cancelled rebuild exits immediately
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

    // Add an orphan thumbnail and verify stats + cleanup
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
fn reader_1to1_render_pipeline_handles_cbz_downscale_upscale_and_cache_spec_changes() {
    let tmp = TempDir::new().unwrap();
    let cbz_path = tmp.path().join("quality_test.cbz");

    // Page 0: high-res 2400x3360, Page 1: low-res 640x896
    let hi_png = make_solid_png(2400, 3360, [220, 220, 220, 255]);
    let lo_png = make_solid_png(640, 896, [200, 200, 200, 255]);
    write_cbz(&cbz_path, &[("01.png", &hi_png), ("02.png", &lo_png)]);

    let mut book = open_book(&cbz_path).expect("open test cbz");
    let mut cache = PageCache::new(64 * 1024 * 1024);
    let max_page_bytes = cache.max_bytes() / 3;

    // 1. FitHeight @ 1280x800, 125% DPI -> target height = 1000, target width = round(800/1.4*1.25)=714
    let cfg_fh = ReaderRenderConfig::new(
        1280.0,
        800.0,
        1.25,
        ViewMode::FitHeight,
        1.0,
        true,
        ReaderResizeFilter::Lanczos3,
        true,
        ReaderSharpenLevel::Light,
    );
    let (p0, k0) =
        decode_and_render_page(book.load_page(0, 0, 0).unwrap(), cfg_fh, false, max_page_bytes)
            .expect("render hi-res page");
    assert_eq!((p0.width, p0.height), (714, 1000));
    assert_eq!((k0.source_width, k0.source_height), (2400, 3360));
    assert_eq!(k0.filter, ReaderResizeFilter::Lanczos3);
    assert_eq!(k0.sharpen, ReaderSharpenLevel::Light);
    cache.insert_with_key(0, p0, k0, Some(0));

    // Low-res page 1 (640x896) upscales to exact 1:1 (714x1000) when upscale_small_pages = true
    let (p1, k1) =
        decode_and_render_page(book.load_page(1, 0, 0).unwrap(), cfg_fh, false, max_page_bytes)
            .expect("upscale lo-res page");
    assert_eq!((p1.width, p1.height), (714, 1000));
    cache.insert_with_key(1, p1, k1, Some(0));
    assert!(cache.contains_matching_config(0, cfg_fh.signature_hash(), Some(false)));

    // 2. Switch filter to Mitchell -> old cached config_hash no longer matches
    let cfg_mitchell = ReaderRenderConfig {
        filter: ReaderResizeFilter::Mitchell,
        ..cfg_fh
    };
    assert!(!cache.contains_matching_config(0, cfg_mitchell.signature_hash(), Some(false)));

    // 3. DoublePageRtl side-by-side at 1360x860 @ 150% DPI -> each slot 678x860 -> height 860*1.5=1290
    let cfg_dp = ReaderRenderConfig::new(
        1360.0,
        860.0,
        1.5,
        ViewMode::DoublePageRtl,
        1.0,
        true,
        ReaderResizeFilter::Mitchell,
        true,
        ReaderSharpenLevel::Off,
    );
    let (p0_dp, k0_dp) =
        decode_and_render_page(book.load_page(0, 0, 0).unwrap(), cfg_dp, true, max_page_bytes)
            .expect("render double page");
    assert_eq!(p0_dp.height, 1290);
    assert_eq!(p0_dp.width, 921);
    assert!(k0_dp.is_double_spread);
    cache.insert_with_key(0, p0_dp, k0_dp, Some(0));
    assert!(cache.current_bytes() <= cache.max_bytes());

    // Reader exit clears cache to 0 bytes
    cache.clear();
    assert_eq!(cache.current_bytes(), 0);
}
