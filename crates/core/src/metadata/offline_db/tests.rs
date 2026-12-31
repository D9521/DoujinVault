use super::*;
use crate::db::{Database, NewBookRecord};
use crate::metadata::eh_translation::parse_eh_translation_json;
use crate::metadata::filename_parser::normalize_title;
use crate::model::{BookFormat, MetadataStatus, TagInput, TagNamespace};
use rusqlite::{Connection, params};
use std::sync::atomic::AtomicBool;
use tempfile::TempDir;

fn make_unmatched_book(
    path: &str,
    raw_filename: &str,
    title: &str,
    page_count: u32,
    cover_sha1: &str,
    lang: &str,
    artists: &[&str],
) -> NewBookRecord {
    NewBookRecord {
        file_path: path.to_string(),
        file_format: BookFormat::Cbz,
        file_size: 4096,
        mtime_secs: 1_700_000_000,
        raw_filename: raw_filename.to_string(),
        title: title.to_string(),
        title_jp: String::new(),
        title_norm: normalize_title(title),
        page_count,
        cover_sha1: cover_sha1.to_string(),
        thumb_rel_path: String::new(),
        language_badge: lang.to_string(),
        metadata_status: MetadataStatus::Tier0,
        source_url: String::new(),
        tags: artists
            .iter()
            .map(|a| TagInput::new(TagNamespace::Artist, *a))
            .collect(),
    }
}

fn create_modern_dump(path: &Path) -> Connection {
    let conn = Connection::open(path).unwrap();
    conn.execute_batch(
        r#"CREATE TABLE "gallery" (
            "gid" INTEGER NOT NULL PRIMARY KEY,
            "token" VARCHAR(255),
            "title" VARCHAR(255),
            "title_jpn" VARCHAR(255),
            "category" VARCHAR(255),
            "thumb" VARCHAR(255),
            "filecount" INTEGER,
            "expunged" INTEGER,
            "removed" INTEGER,
            "posted" INTEGER,
            "rating" REAL,
            "artist" VARCHAR(255),
            "group" VARCHAR(255),
            "parody" VARCHAR(255),
            "character" VARCHAR(255),
            "female" VARCHAR(255),
            "male" VARCHAR(255),
            "language" VARCHAR(255),
            "mixed" VARCHAR(255),
            "other" VARCHAR(255),
            "cosplayer" VARCHAR(255),
            "rest" VARCHAR(255)
        );"#,
    )
    .unwrap();
    conn
}

#[test]
fn parse_python_tag_list_handles_quotes_escapes_and_empty_values() {
    assert!(parse_python_tag_list("").is_empty());
    assert!(parse_python_tag_list("[]").is_empty());
    assert!(parse_python_tag_list("None").is_empty());

    assert_eq!(parse_python_tag_list("['koari']"), vec!["koari"]);
    assert_eq!(
        parse_python_tag_list("['catgirl', 'sole female', 'school gym uniform']"),
        vec!["catgirl", "sole female", "school gym uniform"]
    );
    assert_eq!(
        parse_python_tag_list(r#"["don't", 'it\'s ok', 'a\\b', "he said \"hi\""]"#),
        vec!["don't", "it's ok", r"a\b", r#"he said "hi""#]
    );
    assert_eq!(
        parse_python_tag_list(r"['caf\u00e9', 'x\x20y']"),
        vec!["café", "x y"]
    );
}

#[test]
fn extract_eh_thumb_sha1_validates_url_variants_and_boundaries() {
    let sha = "327b3c0e6f33b586ef81a821d9fd0607bd464620";
    assert_eq!(
        extract_eh_thumb_sha1(&format!(
            "https://ehgt.org/32/7b/{sha}-255758-1050-1500-jpg_l.jpg"
        )),
        Some(sha)
    );
    assert_eq!(
        extract_eh_thumb_sha1(&format!(
            "https://s.exhentai.org/t/32/7b/{sha}_250.jpg?v=1#top"
        )),
        Some(sha)
    );
    assert_eq!(extract_eh_thumb_sha1(""), None);
    assert_eq!(
        extract_eh_thumb_sha1(
            "https://ehgt.org/32/7b/327B3C0E6F33B586EF81A821D9FD0607BD464620-1.jpg"
        ),
        None,
        "must require lowercase 40-char hex"
    );
    assert_eq!(
        extract_eh_thumb_sha1("https://ehgt.org/32/7b/327b3c0e-short.jpg"),
        None
    );
    assert_eq!(
        extract_eh_thumb_sha1(
            "https://ehgt.org/32/7b/zzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzzz-1.jpg"
        ),
        None
    );
}

#[test]
fn modern_split_schema_sha1_exact_fuzzy_and_volume_guard() {
    let tmp = TempDir::new().unwrap();
    let dump_path = tmp.path().join("api_dump.sqlite");
    let dump = create_modern_dump(&dump_path);

    let cover_sha = "327b3c0e6f33b586ef81a821d9fd0607bd464620";
    // 1a. SHA-1 match (English expunged)
    dump.execute(
        r#"INSERT INTO "gallery" VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)"#,
        params![
            1001i64,
            "aaa111",
            "[Koari] Totally Different English Title [English]",
            Option::<&str>::None,
            "Doujinshi",
            format!("https://ehgt.org/32/7b/{cover_sha}-255758-1050-1500-jpg_l.jpg"),
            24i64,
            1i64,
            0i64,
            1_700_000_000i64,
            4.5f64,
            "['koari']",
            "['arisan-antenna']",
            Option::<&str>::None,
            Option::<&str>::None,
            "['catgirl', 'sole female']",
            Option::<&str>::None,
            "['english', 'translated']",
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
        ],
    )
    .unwrap();
    // 1b. SHA-1 match (Chinese active + Hanzi title -> MUST win!)
    dump.execute(
        r#"INSERT INTO "gallery" VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)"#,
        params![
            1002i64,
            "bbb222",
            "[Arisan-Antenna (Koari)] Eat The Rich! [Chinese]",
            "(C71) [ありさんアンテナ (小蟻)] 富豪攻略物語 [中国翻訳]",
            "Doujinshi",
            format!("https://ehgt.org/32/7b/{cover_sha}-255758-1050-1500-jpg_l.jpg"),
            25i64,
            0i64,
            0i64,
            1_700_000_100i64,
            4.8f64,
            "['koari']",
            "['arisan-antenna']",
            Option::<&str>::None,
            Option::<&str>::None,
            "['catgirl', 'sole female']",
            Option::<&str>::None,
            "['chinese', 'translated']",
            Option::<&str>::None,
            "['full color']",
            Option::<&str>::None,
            Option::<&str>::None,
        ],
    )
    .unwrap();
    // 1c. Removed SHA-1 row (must be ignored)
    dump.execute(
        r#"INSERT INTO "gallery" VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)"#,
        params![
            1003i64,
            "ccc333",
            "Removed Row",
            "削除済み",
            "Doujinshi",
            format!("https://ehgt.org/32/7b/{cover_sha}-255758-1050-1500-jpg_l.jpg"),
            24i64,
            0i64,
            1i64,
            1_700_000_200i64,
            4.9f64,
            "['koari']",
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
            "['chinese']",
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
        ],
    )
    .unwrap();

    // 2. Stripped-bracket exact title + Hanzi variant folding (`絕頂` vs `絶頂`)
    dump.execute(
        r#"INSERT INTO "gallery" VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)"#,
        params![
            2001i64,
            "ddd444",
            "(C95) [Monpuchi] Zecchou Summer [Chinese]",
            "(C95) [もんぷち] 絶頂サマー [中国翻訳]",
            "Doujinshi",
            "https://ehgt.org/aa/bb/aaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaaa-100-100-100-jpg_l.jpg",
            22i64,
            0i64,
            0i64,
            1_700_000_300i64,
            4.2f64,
            "['monpuchi']",
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
            "['glasses']",
            Option::<&str>::None,
            "['chinese', 'translated']",
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
        ],
    )
    .unwrap();

    // 3. Volume conflict trap: `彼女催眠 4` MUST NOT match local `彼女催眠`
    dump.execute(
        r#"INSERT INTO "gallery" VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)"#,
        params![
            3001i64,
            "eee555",
            "[Ranshi to Kimi to. (santa)] Kanojo Saimin 4 [Chinese]",
            "[乱視と君と。 (santa)] 彼女催眠 4 [中国翻訳]",
            "Doujinshi",
            "https://ehgt.org/bb/cc/bbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbbb-100-100-100-jpg_l.jpg",
            48i64,
            0i64,
            0i64,
            1_700_000_400i64,
            4.7f64,
            "['santa']",
            "['ranshi to kimi to.']",
            Option::<&str>::None,
            Option::<&str>::None,
            "['mind control']",
            Option::<&str>::None,
            "['chinese', 'translated']",
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
        ],
    )
    .unwrap();

    // 4. Fuzzy match: subtitle + censor char `○` + artist hit within ±5 pages
    dump.execute(
        r#"INSERT INTO "gallery" VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)"#,
        params![
            4001i64,
            "fff666",
            "[TREETOP Helper (Munashimujou)] Nurerape Suketa Seifuku Toilet [Chinese]",
            "[TREETOP Helper (むなしむじょう)] ヌレレイプ。透けた制服 トイレの巨乳JK雌豚肉便所 [中国翻訳]",
            "Doujinshi",
            "https://ehgt.org/cc/dd/cccccccccccccccccccccccccccccccccccccccc-100-100-100-jpg_l.jpg",
            145i64,
            0i64,
            0i64,
            1_700_000_500i64,
            4.6f64,
            "['munashimujou']",
            "['treetop helper']",
            Option::<&str>::None,
            Option::<&str>::None,
            "['big breasts']",
            Option::<&str>::None,
            "['chinese', 'translated']",
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
        ],
    )
    .unwrap();

    // 5. Same-artist DIFFERENT book with identical page count (MUST NOT false-positive match!)
    dump.execute(
        r#"INSERT INTO "gallery" VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)"#,
        params![
            5001i64,
            "ggg777",
            "[santa] Completely Unrelated Story About Cats",
            "[santa] 猫と過ごす穏やかな午後",
            "Doujinshi",
            "https://ehgt.org/dd/ee/dddddddddddddddddddddddddddddddddddddddd-100-100-100-jpg_l.jpg",
            32i64,
            0i64,
            0i64,
            1_700_000_600i64,
            4.1f64,
            "['santa']",
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
            "['japanese']",
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
        ],
    )
    .unwrap();
    // 6. Generic platform title trap (`Fantia` MUST NOT false-match `[Bonsketch] Fantiaプランまとめ 愛華ママ`)
    dump.execute(
        r#"INSERT INTO "gallery" VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)"#,
        params![
            6001i64,
            "hhh888",
            "[Sakeitiba (Samon Shiu)] Fantia",
            "左門のファンティア (左門しう) Fantia",
            "Image Set",
            "https://ehgt.org/ee/ff/eeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeeee-100-100-100-jpg_l.jpg",
            33i64,
            0i64,
            0i64,
            1_700_000_700i64,
            4.0f64,
            "['samon shiu']",
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
        ],
    )
    .unwrap();
    drop(dump);

    let mut db = Database::open_in_memory().unwrap();
    let b_sha1 = db
        .upsert_book(&make_unmatched_book(
            r"D:\random_999.cbz",
            "random_file_name_no_match.cbz",
            "random_file_name_no_match",
            24,
            cover_sha,
            "中",
            &[],
        ))
        .unwrap();
    let b_exact = db
        .upsert_book(&make_unmatched_book(
            r"D:\b2.cbz",
            "[もんぷち] 絕頂サマー [無邪気漢化組].cbz",
            "絕頂サマー",
            20,
            "",
            "中",
            &["もんぷち"],
        ))
        .unwrap();
    let b_vol_conflict = db
        .upsert_book(&make_unmatched_book(
            r"D:\b3.cbz",
            "[乱視と君と。 (santa)] 彼女催眠.cbz",
            "彼女催眠",
            48,
            "",
            "中",
            &["santa"],
        ))
        .unwrap();
    let b_fuzzy = db
        .upsert_book(&make_unmatched_book(
            r"D:\b4.cbz",
            "[TREETOP Helper (むなしむじょう)] ヌレレイプ。透けた制服-トイレの巨乳J○雌豚肉便所 [Chinese].cbz",
            "ヌレレイプ。透けた制服-トイレの巨乳J○雌豚肉便所",
            147,
            "",
            "中",
            &["むなしむじょう"],
        ))
        .unwrap();
    let b_same_artist_diff = db
        .upsert_book(&make_unmatched_book(
            r"D:\b5.cbz",
            "[santa] 異世界の魔法学園冒険記.cbz",
            "異世界の魔法学園冒険記",
            32,
            "",
            "日",
            &["santa"],
        ))
        .unwrap();
    let b_generic_platform = db
        .upsert_book(&make_unmatched_book(
            r"D:\b6.cbz",
            "[Bonsketch (ぼんすけ)] Fantiaプランまとめ 愛華ママ _ Fantia计划汇总 爱华妈妈 [Chinese].cbz",
            "Fantiaプランまとめ 愛華ママ _ Fantia计划汇总 爱华妈妈",
            34,
            "",
            "中",
            &["ぼんすけ"],
        ))
        .unwrap();

    let dict = parse_eh_translation_json(
        r#"{"data":[{"namespace":"female","data":{"catgirl":{"name":"貓娘"},"glasses":{"name":"眼鏡"}}}]}"#,
    )
    .unwrap();

    let summary = run_offline_batch_match(&mut db, &dump_path, Some(&dict)).unwrap();
    assert!(!summary.cancelled);
    assert_eq!(summary.scanned_unmatched, 6);
    assert_eq!(summary.matched_count, 3);
    assert_eq!(summary.matched_by_sha1, 1);
    assert_eq!(summary.matched_by_exact_title, 1);
    assert_eq!(summary.matched_by_fuzzy, 1);

    // SHA-1 hit must pick Chinese active Hanzi edition #1002 and translate `catgirl -> 貓娘`
    let d1 = db.get_book_detail(b_sha1).unwrap();
    assert_eq!(d1.source_url, "https://e-hentai.org/g/1002/bbb222/");
    assert_eq!(d1.metadata_status, MetadataStatus::Tier1);
    assert!(
        d1.tags
            .iter()
            .any(|t| t.namespace == TagNamespace::Female && t.name_zh == "貓娘")
    );

    // Exact stripped title + Hanzi variant folding
    let d2 = db.get_book_detail(b_exact).unwrap();
    assert_eq!(d2.source_url, "https://e-hentai.org/g/2001/ddd444/");
    assert!(
        d2.tags
            .iter()
            .any(|t| t.namespace == TagNamespace::Female && t.name_zh == "眼鏡")
    );

    // Volume conflict MUST remain unmatched
    let d3 = db.get_book_detail(b_vol_conflict).unwrap();
    assert_eq!(d3.metadata_status, MetadataStatus::Tier0);
    assert!(d3.source_url.is_empty());

    // Fuzzy censor-char match must hit #4001
    let d4 = db.get_book_detail(b_fuzzy).unwrap();
    assert_eq!(d4.source_url, "https://e-hentai.org/g/4001/fff666/");

    // Same artist different title must remain unmatched
    let d5 = db.get_book_detail(b_same_artist_diff).unwrap();
    assert_eq!(d5.metadata_status, MetadataStatus::Tier0);
    assert!(d5.source_url.is_empty());

    // Generic platform title (`Fantia`) must NOT false-match unrelated Fantia compilation
    let d6 = db.get_book_detail(b_generic_platform).unwrap();
    assert_eq!(d6.metadata_status, MetadataStatus::Tier0);
    assert!(d6.source_url.is_empty());
}

#[test]
fn sidecar_fts5_build_staleness_cancel_and_sub_50ms_search() {
    let tmp = TempDir::new().unwrap();
    let dump_path = tmp.path().join("api_dump.sqlite");
    let sidecar_path = default_sidecar_path(tmp.path());
    let dump = create_modern_dump(&dump_path);

    let target_sha = "1234567890abcdef1234567890abcdef12345678";
    dump.execute(
        r#"INSERT INTO "gallery" VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)"#,
        params![
            7001i64,
            "tok7001",
            "[Santa] Kanojo Saimin 1 [Chinese]",
            "[乱視と君と。 (santa)] 彼女催眠 1 [中国翻訳]",
            "Doujinshi",
            format!("https://ehgt.org/12/34/{target_sha}-12345-800-1200-jpg_l.jpg"),
            48i64,
            0i64,
            0i64,
            1_700_000_000i64,
            4.8f64,
            "['santa']",
            "['ranshi to kimi to.']",
            Option::<&str>::None,
            Option::<&str>::None,
            "['mind control', 'sole female']",
            Option::<&str>::None,
            "['chinese', 'translated']",
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
        ],
    )
    .unwrap();
    dump.execute(
        r#"INSERT INTO "gallery" VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)"#,
        params![
            7002i64,
            "tok7002",
            "[Santa] Kanojo Saimin 4 [Chinese]",
            "[乱視と君と。 (santa)] 彼女催眠 4 [中国翻訳]",
            "Doujinshi",
            "https://ehgt.org/56/78/5678567856785678567856785678567856785678-12345-800-1200-jpg_l.jpg",
            48i64,
            0i64,
            0i64,
            1_700_000_000i64,
            4.7f64,
            "['santa']",
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
            "['mind control']",
            Option::<&str>::None,
            "['chinese', 'translated']",
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
        ],
    )
    .unwrap();
    dump.execute(
        r#"INSERT INTO "gallery" VALUES (?1,?2,?3,?4,?5,?6,?7,?8,?9,?10,?11,?12,?13,?14,?15,?16,?17,?18,?19,?20,?21,?22)"#,
        params![
            7003i64,
            "tok7003",
            "[Monpuchi] Zecchou Paradise [Chinese]",
            "[もんぷち] 絶頂パラダイス [中国翻訳]",
            "Doujinshi",
            "https://ehgt.org/99/aa/99aa99aa99aa99aa99aa99aa99aa99aa99aa99aa-12345-800-1200-jpg_l.jpg",
            28i64,
            0i64,
            0i64,
            1_700_000_000i64,
            4.5f64,
            "['monpuchi']",
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
            "['glasses']",
            Option::<&str>::None,
            "['chinese']",
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
            Option::<&str>::None,
        ],
    )
    .unwrap();
    drop(dump);

    assert_eq!(
        inspect_offline_sidecar(&dump_path, &sidecar_path),
        OfflineSidecarStatus::Missing
    );

    // Pre-cancelled build should clean up `.building` file and leave status Missing
    let cancel_now = AtomicBool::new(true);
    let _ =
        build_offline_sidecar_index(&dump_path, &sidecar_path, Some(&cancel_now), |_| {}).unwrap();
    assert!(!sidecar_path.with_extension("sqlite.building").exists());

    // Normal full build
    let report = build_offline_sidecar_index(&dump_path, &sidecar_path, None, |_| {}).unwrap();
    assert!(!report.cancelled);
    assert_eq!(report.indexed_rows, 3);
    assert!(matches!(
        inspect_offline_sidecar(&dump_path, &sidecar_path),
        OfflineSidecarStatus::Ready {
            indexed_rows: 3,
            ..
        }
    ));

    let dict = parse_eh_translation_json(
        r#"{"data":[{"namespace":"female","data":{"mind control":{"name":"催眠"},"glasses":{"name":"眼鏡"}}}]}"#,
    )
    .unwrap();

    // Traditional Chinese query `絕頂パラダイス` matches Shinjitai `絶頂パラダイス` via FTS5 trigram!
    let t0 = std::time::Instant::now();
    let req_hanzi = OfflineSearchRequest {
        title: "絕頂パラダイス",
        extra_titles: &[],
        artists: &["もんぷち".to_string()],
        local_pages: 28,
        local_lang: "中",
        cover_sha1: "",
        max_results: 20,
        prehydrate_limit: 3,
    };
    let hits = search_offline_book_candidates(
        &dump_path,
        Some(&sidecar_path),
        &req_hanzi,
        Some(&dict),
        None,
    )
    .unwrap();
    assert!(t0.elapsed().as_millis() < 200);
    assert!(!hits.is_empty());
    assert_eq!(hits[0].source_url, "https://e-hentai.org/g/7003/tok7003/");
    assert!(
        hits[0]
            .tags
            .iter()
            .any(|t| t.namespace == TagNamespace::Female && t.name_zh.as_deref() == Some("眼鏡"))
    );

    // SHA-1 search floats #7001 to rank #1 even with unrelated title
    let req_sha = OfflineSearchRequest {
        title: "Completely Unrelated",
        extra_titles: &[],
        artists: &[],
        local_pages: 48,
        local_lang: "中",
        cover_sha1: target_sha,
        max_results: 20,
        prehydrate_limit: 1,
    };
    let sha_hits = search_offline_book_candidates(
        &dump_path,
        Some(&sidecar_path),
        &req_sha,
        Some(&dict),
        None,
    )
    .unwrap();
    assert_eq!(
        sha_hits[0].source_url,
        "https://e-hentai.org/g/7001/tok7001/"
    );
    assert!(sha_hits[0].visual_verified);

    // O(1) PK hydration by gid
    let gid = extract_ehentai_gid(&sha_hits[0].source_url).unwrap();
    assert_eq!(gid, 7001);
    let hydrated = hydrate_offline_gallery_by_gid(&dump_path, gid, Some(&dict))
        .unwrap()
        .unwrap();
    assert!(
        hydrated
            .tags
            .iter()
            .any(|t| t.namespace == TagNamespace::Female && t.name_zh.as_deref() == Some("催眠"))
    );

    // Streaming fallback (no sidecar) also works
    let stream_hits =
        search_offline_book_candidates(&dump_path, None, &req_hanzi, Some(&dict), None).unwrap();
    assert_eq!(
        stream_hits[0].source_url,
        "https://e-hentai.org/g/7003/tok7003/"
    );

    // Modifying dump file size makes sidecar Stale
    {
        let conn = Connection::open(&dump_path).unwrap();
        let padding = "x".repeat(8192);
        conn.execute(
            r#"INSERT INTO "gallery" (gid, token, title, filecount, expunged, removed) VALUES (9999, 'z', ?1, 10, 0, 0)"#,
            [&padding],
        )
        .unwrap();
    }
    assert_eq!(
        inspect_offline_sidecar(&dump_path, &sidecar_path),
        OfflineSidecarStatus::Stale
    );
}
