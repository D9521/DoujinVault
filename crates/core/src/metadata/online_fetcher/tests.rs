use super::http::{HTTP_TIMEOUT, build_agent};
use super::*;
use crate::metadata::filename_parser::normalize_title;
use crate::metadata::proxy::build_agent_config;
use crate::model::{ProxyMode, TagNamespace};
use std::sync::atomic::AtomicBool;
use std::time::{Duration, Instant};

#[test]
fn parses_nhentai_and_ehentai_references() {
    assert_eq!(
        parse_online_reference("706044").unwrap(),
        OnlineReference::Nhentai { id: 706044 }
    );
    assert_eq!(
        parse_online_reference("https://nhentai.net/g/706044/").unwrap(),
        OnlineReference::Nhentai { id: 706044 }
    );
    assert_eq!(
        extract_nhentai_id("https://nhentai.net/g/706044/").as_deref(),
        Some("706044")
    );
    assert_eq!(
        parse_online_reference("https://e-hentai.org/g/2345678/a1b2c3d4e5/").unwrap(),
        OnlineReference::EHentai {
            gid: 2345678,
            token: "a1b2c3d4e5".to_string()
        }
    );
    assert!(parse_online_reference("not-a-valid-url").is_err());
}

#[test]
fn formats_api_key_headers_and_cleans_smart_queries() {
    assert_eq!(format_auth_header("nh_abc123"), "Key nh_abc123");
    assert_eq!(format_auth_header("Bearer tok_xyz"), "Bearer tok_xyz");
    assert_eq!(format_auth_header("Key already_key"), "Key already_key");

    let qs = build_smart_queries(
        "変幻装姫シャインミラージュ 砕かれるプライド - 变幻装姬闪耀幻影 [汉化]",
        &["でいぶいーと".to_string()],
    );
    assert_eq!(
        qs[0],
        "変幻装姫シャインミラージュ 砕かれるプライド でいぶいーと"
    );
    assert_eq!(qs[1], "変幻装姫シャインミラージュ 砕かれるプライド");
    assert!(qs.iter().any(|q| q == "变幻装姬闪耀幻影"));

    let qs_inner = build_smart_queries("推しの【センシティブな】本。", &["鏡植草".to_string()]);
    assert_eq!(qs_inner[0], "推しの【センシティブな】本。 鏡植草");
    assert_eq!(qs_inner[1], "推しの【センシティブな】本。");
    assert!(qs_inner.iter().any(|q| q == "推しの センシティブな 本。"));

    let qs_vol = build_smart_queries("にじエロトラップダンジョン部5", &["鏡植草".to_string()]);
    assert!(qs_vol.iter().any(|q| q == "にじエロトラップダンジョン部"));
}

#[test]
fn parses_nhentai_v2_search_flat_schema_and_v2_full_gallery() {
    let nh_v2_search = r#"{
        "result": [{
            "id": 621923,
            "media_id": "3730635",
            "english_title": "[30min-5000yen (Kagami Uekusa)] Niji Ero Trap Dungeon-bu 5 (Inui Toko) [English] [Digital]",
            "japanese_title": "[30分5000円ポッキリ (鏡植草)] にじエロトラップダンジョン部5 (戌亥とこ) [英訳] [DL版]",
            "thumbnail": "galleries/3730635/thumb.webp",
            "num_pages": 35,
            "tag_ids": [2937, 6343]
        }],
        "num_pages": 1,
        "per_page": 25,
        "total": 1
    }"#;
    let search_list = parse_nhentai_search_json(nh_v2_search, 25).unwrap();
    assert_eq!(search_list.len(), 1);
    assert_eq!(search_list[0].source_url, "https://nhentai.net/g/621923/");
    assert_eq!(
        search_list[0].cover_url,
        "https://t.nhentai.net/galleries/3730635/thumb.webp"
    );
    assert_eq!(search_list[0].language_badge, "英");
    assert_eq!(search_list[0].page_count, 35);

    let score = score_candidate_detailed(
        &search_list[0],
        &MatchContext {
            local_title_norm: &normalize_title("にじエロトラップダンジョン部5"),
            local_pages: 35,
            local_artists: &["鏡植草".to_string()],
            local_lang: "中",
            hash_matched: false,
        },
    );
    assert!(
        score >= 95,
        "exact jp title + exact pages + artist in title should score high: {score}"
    );

    let nh_v2_detail = r#"{
        "id": 706044,
        "media_id": "4404816",
        "title": {
            "english": "[Unahouse (Unacchi)] Kanzen Haiboku",
            "japanese": "完全敗北。",
            "pretty": "Kanzen Haiboku"
        },
        "cover": { "path": "galleries/4404816/cover.webp", "width": 350, "height": 486 },
        "num_pages": 35,
        "tags": [
            { "type": "artist", "name": "unacchi" },
            { "type": "group", "name": "unahouse" },
            { "type": "language", "name": "chinese" },
            { "type": "tag", "name": "big breasts" }
        ]
    }"#;
    let full = parse_nhentai_gallery_json(nh_v2_detail).unwrap();
    assert_eq!(full.title, "Kanzen Haiboku");
    assert_eq!(
        full.cover_url,
        "https://t.nhentai.net/galleries/4404816/cover.webp"
    );
    assert_eq!(full.language_badge, "中");
    assert_eq!(full.tags.len(), 4);
}

#[test]
fn scores_sha1_hash_hits_with_high_confidence_and_prefers_matching_pages_and_chinese() {
    let eh_jp = FetchedMetadata {
        title: "[30min-5000yen (Kagami Uekusa)] Oshi no Sensitive na Hon".to_string(),
        title_jp: String::new(),
        page_count: 21,
        cover_url: String::new(),
        source_url: "https://e-hentai.org/g/1001/abcdef1234/".to_string(),
        source_name: "E-Hentai".to_string(),
        language_badge: "日".to_string(),
        confidence: 0,
        visual_verified: false,
        tags: Vec::new(),
    };
    let eh_zh = FetchedMetadata {
        language_badge: "中".to_string(),
        source_url: "https://e-hentai.org/g/1002/abcdef5678/".to_string(),
        ..eh_jp.clone()
    };
    let eh_wrong_pages = FetchedMetadata {
        page_count: 45,
        source_url: "https://e-hentai.org/g/1003/abcdef9999/".to_string(),
        ..eh_zh.clone()
    };

    let ctx = MatchContext {
        local_title_norm: "完全不同的中文譯名",
        local_pages: 21,
        local_artists: &[],
        local_lang: "中",
        hash_matched: true,
    };
    let s_jp = score_candidate_detailed(&eh_jp, &ctx);
    let s_zh = score_candidate_detailed(&eh_zh, &ctx);
    let s_wrong_p = score_candidate_detailed(&eh_wrong_pages, &ctx);

    assert!(
        s_jp >= 75,
        "SHA-1 hash match floor must be >= 75, got {s_jp}"
    );
    assert!(
        s_zh > s_jp,
        "Chinese match ({s_zh}) must outrank JP ({s_jp})"
    );
    assert!(
        s_zh > s_wrong_p,
        "Exact page count ({s_zh}) must outrank mismatched pages ({s_wrong_p})"
    );
}

#[test]
fn parses_nhentai_v1_v2_ehentai_and_custom_third_party_json() {
    let nh_v1 = r#"{
        "results": [{
            "id": 706044,
            "media_id": "3123456",
            "title": { "english": "[Unahouse (Unacchi)] Kanzen Haiboku", "japanese": "完全敗北。", "pretty": "Kanzen Haiboku" },
            "num_pages": 35,
            "tags": [
                { "type": "artist", "name": "unacchi" },
                { "type": "group", "name": "unahouse" },
                { "type": "language", "name": "chinese" },
                { "type": "tag", "name": "big breasts" }
            ]
        }]
    }"#;
    let list = parse_nhentai_search_json(nh_v1, 3).unwrap();
    assert_eq!(list.len(), 1);
    assert_eq!(list[0].title, "Kanzen Haiboku");
    assert_eq!(list[0].page_count, 35);
    assert_eq!(list[0].language_badge, "中");

    let score = score_candidate(&list[0], "kanzenhaiboku", 35, &["unacchi".to_string()]);
    assert!(
        score >= 85,
        "exact title+pages+artist should score high: {score}"
    );

    let eh_html = r#"<a href="https://e-hentai.org/g/2987654/a1b2c3d4e5/">Book 1</a>
                     <a href="https://e-hentai.org/g/2987654/a1b2c3d4e5/">Dup</a>
                     <a href="/g/1112223/ff00aa11bb/">Book 2</a>"#;
    let links = parse_ehentai_links_from_html(eh_html, 5);
    assert_eq!(
        links,
        vec![
            (2987654, "a1b2c3d4e5".to_string()),
            (1112223, "ff00aa11bb".to_string())
        ]
    );

    let eh_gdata = r#"{
        "gmetadata": [{
            "gid": 3313982,
            "token": "2f30945c20",
            "title": "(C101) [ACTIVA] &quot;Title&quot; &amp; More",
            "title_jpn": "タイトル",
            "category": "Doujinshi",
            "thumb": "https://ehgt.org/t.jpg",
            "filecount": "44",
            "tags": ["language:chinese", "artist:smac"]
        }]
    }"#;
    let eh_parsed = parse_ehentai_gdata_json(eh_gdata).unwrap();
    assert_eq!(eh_parsed.title, "(C101) [ACTIVA] \"Title\" & More");
    assert_eq!(eh_parsed.language_badge, "中");

    let custom = r#"{
        "items": [{
            "title": "Third Party Book",
            "title_jp": "サードパーティ本",
            "pages": 42,
            "url": "https://mirror.example/g/42",
            "tags": ["female:glasses", "artist:sample_artist", "language:chinese"]
        }]
    }"#;
    let custom_list = parse_custom_source_json(custom, "MyMirror", 3).unwrap();
    assert_eq!(custom_list.len(), 1);
    assert_eq!(custom_list[0].source_name, "MyMirror");
    assert_eq!(custom_list[0].page_count, 42);
    assert_eq!(custom_list[0].language_badge, "中");
    assert!(
        custom_list[0]
            .tags
            .iter()
            .any(|t| t.namespace == TagNamespace::Female && t.name == "glasses")
    );
}

#[test]
fn build_agent_uses_native_tls_and_https_handshake_does_not_panic() {
    let (cfg, _) = build_agent_config(ProxyMode::Direct, None, HTTP_TIMEOUT)
        .expect("default agent config must build");
    assert_eq!(
        cfg.tls_config().provider(),
        ureq::tls::TlsProvider::NativeTls,
        "ureq must explicitly use NativeTls when rustls feature is disabled"
    );
    assert!(matches!(
        cfg.tls_config().root_certs(),
        ureq::tls::RootCerts::PlatformVerifier
    ));

    let http_cfg = OnlineFetchConfig::from_settings("", ProxyMode::Custom, "http://127.0.0.1:7890");
    let socks_cfg =
        OnlineFetchConfig::from_settings("", ProxyMode::Custom, "socks5://127.0.0.1:1080");
    let bad_cfg = OnlineFetchConfig::from_settings("", ProxyMode::Custom, "://bad-proxy-url");
    assert!(build_agent(&http_cfg).is_ok());
    assert!(build_agent(&socks_cfg).is_ok());
    assert!(build_agent(&bad_cfg).is_err());

    let listener = std::net::TcpListener::bind("127.0.0.1:0").expect("bind local test listener");
    let port = listener.local_addr().unwrap().port();
    let accept_thread = std::thread::spawn(move || {
        let _ = listener.accept();
    });

    let direct_cfg = OnlineFetchConfig::from_settings("", ProxyMode::Direct, "");
    let agent = build_agent(&direct_cfg).expect("build_agent(Direct) must succeed");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        agent
            .get(&format!(
                "https://127.0.0.1:{port}/api/v2/search?query=test"
            ))
            .call()
    }));
    let _ = accept_thread.join();

    let call_res = result.expect("HTTPS request via NativeTls must never panic");
    assert!(
        call_res.is_err(),
        "connection to immediate-close local TCP listener must return clean Err"
    );
}

#[test]
fn sleep_cancelable_exits_immediately_when_flag_is_set() {
    let cancel = AtomicBool::new(true);
    let started = Instant::now();
    let completed = sleep_cancelable(Duration::from_secs(10), Some(&cancel));
    assert!(!completed);
    assert!(
        started.elapsed() < Duration::from_millis(500),
        "cancelled backoff sleep must return immediately"
    );
}

#[test]
fn sanitizes_nhentai_hyphens_builds_artist_page_queries_and_blocks_false_positives() {
    assert_eq!(
        sanitize_nhentai_text_query("Victim Girls 14 -Sleeping Beauties-"),
        "Victim Girls 14 Sleeping Beauties"
    );
    assert_eq!(
        sanitize_nhentai_text_query("らぶりーあいなちゃん❤❤❤"),
        "らぶりーあいなちゃん"
    );

    let mut aliases = ArtistAliasMap::default();
    aliases
        .artist_aliases
        .insert("ごまゴリラ".to_string(), vec!["goma gorilla".to_string()]);
    aliases.group_aliases.insert(
        "黒ごま製造工場".to_string(),
        vec!["kurogoma seizou koujou".to_string()],
    );

    let sqs = build_nhentai_structured_queries(
        &["ごまゴリラ".to_string(), "黒ごま製造工場".to_string()],
        Some(&aliases),
        62,
    );
    assert_eq!(sqs[0], "artist:\"goma gorilla\" pages:>=57 pages:<=67");
    assert_eq!(
        sqs[1],
        "group:\"kurogoma seizou koujou\" pages:>=57 pages:<=67"
    );

    let wrong_book = FetchedMetadata {
        title: "[Kurogoma Seizou Koujou (Goma Gorilla)] Shiriana Benjo Kai [Chinese]".to_string(),
        title_jp: "[黒ごま製造工場 (ごまゴリラ)] 尻穴便女 壊 [中国翻訳]".to_string(),
        page_count: 62,
        cover_url: String::new(),
        source_url: "https://nhentai.net/g/541857/".to_string(),
        source_name: "nhentai".to_string(),
        language_badge: "中".to_string(),
        confidence: 0,
        visual_verified: false,
        tags: Vec::new(),
    };
    let right_book = FetchedMetadata {
        title: "[Kurogoma Seizou Koujou (Goma Gorilla)] Fukujuu OL [Chinese]".to_string(),
        title_jp: "[黒ごま製造工場 (ごまゴリラ)] 服従OL [中国翻訳] [無修正]".to_string(),
        page_count: 64,
        source_url: "https://nhentai.net/g/639524/".to_string(),
        ..wrong_book.clone()
    };

    let ctx = MatchContext {
        local_title_norm: &normalize_title("服従OL"),
        local_pages: 62,
        local_artists: &aliases.expand_artists(&["ごまゴリラ".to_string()]),
        local_lang: "中",
        hash_matched: false,
    };
    let wrong_score = score_candidate_detailed(&wrong_book, &ctx);
    let right_score = score_candidate_detailed(&right_book, &ctx);
    assert!(
        wrong_score <= 45,
        "different title by same artist with same pages must be capped <= 45, got {wrong_score}"
    );
    assert!(
        right_score >= 95,
        "exact title match via artist+pages query must score >= 95, got {right_score}"
    );

    let censored_cand = FetchedMetadata {
        title: "Omanko ni wa Katenakatta yo".to_string(),
        title_jp: "[百々ふぐり (しんどう)] おまんこには勝てなかったよ".to_string(),
        page_count: 24,
        cover_url: String::new(),
        source_url: "https://nhentai.net/g/155555/".to_string(),
        source_name: "nhentai".to_string(),
        language_badge: "中".to_string(),
        confidence: 0,
        visual_verified: false,
        tags: Vec::new(),
    };
    let s_censored = score_candidate_detailed(
        &censored_cand,
        &MatchContext {
            local_title_norm: &normalize_title("おま●こには勝てなかったよ"),
            local_pages: 24,
            local_artists: &["しんどう".to_string()],
            local_lang: "中",
            hash_matched: false,
        },
    );
    assert!(
        s_censored >= 80,
        "censored symbol variant should match cleanly: {s_censored}"
    );
}

#[test]
fn handles_messy_filenames_cjk_digits_digit_boundaries_kanji_variants_and_hanzi_priority() {
    use crate::metadata::filename_parser::{infer_artists_from_parent_dir, parse_doujin_filename};
    use std::path::Path;

    // 1. Trailing `v2` no longer blocks peeling `(C100)` / `[satoritokoishi汉化]` / `[个人重嵌]`
    let p_kanojo = parse_doujin_filename(
        "[乱視と君と。 (santa)] 彼女催眠 1 (C100) [satoritokoishi汉化] [个人重嵌] v2.cbz",
    );
    assert_eq!(p_kanojo.title, "彼女催眠 1");
    assert_eq!(p_kanojo.artists, vec!["santa"]);
    assert_eq!(p_kanojo.group.as_deref(), Some("乱視と君と。"));

    // 2. Truncated unclosed trailing bracket `(紅` no longer blocks peeling `(東方Project)`
    let p_trunc = parse_doujin_filename(
        "[ナギヤマスギ (那岐山)] 東方陵辱29 でっち上げ記事で恨みを買い監禁された文 (東方Project) (紅.cbz",
    );
    assert_eq!(
        p_trunc.title,
        "東方陵辱29 でっち上げ記事で恨みを買い監禁された文"
    );

    // 3. Leading bare date `19.12 ` and post-artist magazine `(COMIC失楽天 ...)`
    let p_date = parse_doujin_filename(
        "19.12 (C97) [ヒツジ企画 (むねしろ)] イモウトハメスオーク [原来如此万能事务所汉化组].cbz",
    );
    assert_eq!(p_date.title, "イモウトハメスオーク");
    assert_eq!(p_date.artists, vec!["むねしろ"]);

    let p_mag = parse_doujin_filename(
        "[もんぷち] (COMIC失楽天 2017年05月号) 暇つぶしシましょ！ [MJK-17-Z576] [無邪気漢化組].cbz",
    );
    assert_eq!(p_mag.title, "暇つぶしシましょ！");

    // 4. Parent folder artist inference ignores generic roots but extracts author folders
    assert!(infer_artists_from_parent_dir(Path::new(r"H:\二次元\adult_manga\book.cbz")).is_empty());
    let folder_artists = infer_artists_from_parent_dir(Path::new(
        r"H:\二次元\adult_manga\乱視と君と。 (santa)\book.cbz",
    ));
    assert!(folder_artists.iter().any(|a| a == "santa"));
    assert!(folder_artists.iter().any(|a| a == "乱視と君と。"));

    // 5. CJK<->ASCII spacing fixes nhentai search tokenization (`東方陵辱14` -> `東方陵辱 14`)
    assert_eq!(sanitize_nhentai_text_query("東方陵辱14"), "東方陵辱 14");
    assert_eq!(sanitize_nhentai_text_query("東方陵辱16"), "東方陵辱 16");

    // 6. Digit-boundary guard prevents `東方陵辱4` from falsely matching `東方陵辱42`
    let wrong_vol42 = FetchedMetadata {
        title: "[Nagiyamasugi (Nagiyama)] Touhou Ryoujoku 42 Reimu [English]".to_string(),
        title_jp: "[ナギヤマスギ (那岐山)] 東方陵辱42 霊夢".to_string(),
        page_count: 18,
        cover_url: String::new(),
        source_url: "https://nhentai.net/g/551957/".to_string(),
        source_name: "nhentai".to_string(),
        language_badge: "英".to_string(),
        confidence: 0,
        visual_verified: false,
        tags: Vec::new(),
    };
    let s_vol4_vs_42 = score_candidate_detailed(
        &wrong_vol42,
        &MatchContext {
            local_title_norm: &normalize_title("東方陵辱4"),
            local_pages: 18,
            local_artists: &["那岐山".to_string()],
            local_lang: "中",
            hash_matched: false,
        },
    );
    assert!(
        s_vol4_vs_42 <= 45,
        "vol 4 must never match vol 42, got {s_vol4_vs_42}"
    );

    // 7. Volume-1 equivalence (`彼女催眠 1` matches `#519736` `[乱視と君と。 (santa)] 彼女催眠`)
    // AND Hanzi/Chinese candidate beats English-only candidate!
    let kanojo_en = FetchedMetadata {
        title: "[Ranshi to Kimi to. (santa)] Kanojo Saimin [English]".to_string(),
        title_jp: String::new(),
        page_count: 48,
        cover_url: String::new(),
        source_url: "https://nhentai.net/g/519730/".to_string(),
        source_name: "nhentai".to_string(),
        language_badge: "英".to_string(),
        confidence: 92,
        visual_verified: false,
        tags: Vec::new(),
    };
    let mut kanojo_zh = FetchedMetadata {
        title: "[Ranshi to Kimi to. (santa)] Kanojo Saimin [Chinese] [Digital]".to_string(),
        title_jp: "[乱視と君と。 (santa)] 彼女催眠 [中国翻訳] [DL版]".to_string(),
        page_count: 48,
        cover_url: String::new(),
        source_url: "https://nhentai.net/g/519736/".to_string(),
        source_name: "nhentai".to_string(),
        language_badge: "中".to_string(),
        confidence: 0,
        visual_verified: false,
        tags: Vec::new(),
    };
    kanojo_zh.confidence = score_candidate_detailed(
        &kanojo_zh,
        &MatchContext {
            local_title_norm: &normalize_title(&p_kanojo.title),
            local_pages: 48,
            local_artists: &p_kanojo.artists,
            local_lang: "中",
            hash_matched: false,
        },
    );
    assert!(
        kanojo_zh.confidence >= 95,
        "vol-1 Hanzi match should score >= 95, got {}",
        kanojo_zh.confidence
    );
    assert!(candidate_has_hanzi(&kanojo_zh));
    assert!(!candidate_has_hanzi(&kanojo_en));

    let mut pair = vec![
        FetchedMetadata {
            confidence: 90,
            ..kanojo_en
        },
        FetchedMetadata {
            confidence: 88,
            ..kanojo_zh.clone()
        },
    ];
    sort_candidates_prefer_hanzi(&mut pair, "");
    assert_eq!(
        pair[0].source_url, "https://nhentai.net/g/519736/",
        "Hanzi-titled candidate must win tie-break over English-only"
    );

    // 8. Traditional/Shinjitai Kanji variant folding (`絕頂❤ミキちゃん` matches `絶頂❤ミキちゃん`)
    let trad_cand = FetchedMetadata {
        title: "Zecchou Miki-chan".to_string(),
        title_jp: "[きょくちょ] 絶頂❤ミキちゃん".to_string(),
        page_count: 6,
        cover_url: String::new(),
        source_url: "https://nhentai.net/g/260000/".to_string(),
        source_name: "nhentai".to_string(),
        language_badge: "中".to_string(),
        confidence: 0,
        visual_verified: false,
        tags: Vec::new(),
    };
    let s_trad = score_candidate_detailed(
        &trad_cand,
        &MatchContext {
            local_title_norm: &normalize_title("絕頂❤ミキちゃん"),
            local_pages: 6,
            local_artists: &["きょくちょ".to_string()],
            local_lang: "中",
            hash_matched: false,
        },
    );
    assert!(
        s_trad >= 95,
        "Traditional/Japanese Kanji variants should match cleanly, got {s_trad}"
    );
}

#[test]
fn sort_candidates_prefer_hanzi_maintains_strict_total_order_under_cycle_and_stress_inputs() {
    let make_cand = |id: u32, title_jp: &str, lang: &str, confidence: u8| FetchedMetadata {
        title: format!("English Title {id}"),
        title_jp: title_jp.to_string(),
        page_count: 32,
        cover_url: String::new(),
        source_url: format!("https://nhentai.net/g/{id}/"),
        source_name: "nhentai".to_string(),
        language_badge: lang.to_string(),
        confidence,
        visual_verified: false,
        tags: Vec::new(),
    };

    // 1. All 6 permutations of triples that previously violated transitivity under `abs_diff <= 4`
    let cycle_triples = [
        [
            make_cand(1, "", "英", 90),
            make_cand(2, "漢字標題A", "日", 88),
            make_cand(3, "漢字標題B", "中", 85),
        ],
        [
            make_cand(10, "", "英", 90),
            make_cand(11, "", "中", 88),
            make_cand(12, "漢字標題C", "英", 85),
        ],
    ];
    let perms: [[usize; 3]; 6] = [
        [0, 1, 2],
        [0, 2, 1],
        [1, 0, 2],
        [1, 2, 0],
        [2, 0, 1],
        [2, 1, 0],
    ];
    for base in &cycle_triples {
        let mut expected_order: Option<Vec<String>> = None;
        for perm in perms {
            let mut list = vec![
                base[perm[0]].clone(),
                base[perm[1]].clone(),
                base[perm[2]].clone(),
            ];
            sort_candidates_prefer_hanzi(&mut list, "中");
            let urls: Vec<String> = list.iter().map(|c| c.source_url.clone()).collect();
            if let Some(ref exp) = expected_order {
                assert_eq!(&urls, exp, "sorting order must be permutation-independent");
            } else {
                expected_order = Some(urls);
            }
        }
    }

    // 2. Verify Hanzi + Chinese preference while preserving large confidence gap dominance
    let mut mixed = vec![
        make_cand(101, "", "英", 90),
        make_cand(102, "彼女催眠", "日", 88),
        make_cand(103, "彼女催眠 [中国翻訳]", "中", 88),
        make_cand(104, "", "英", 99),
    ];
    sort_candidates_prefer_hanzi(&mut mixed, "中");
    assert_eq!(mixed[0].source_url, "https://nhentai.net/g/104/");
    assert_eq!(mixed[1].source_url, "https://nhentai.net/g/103/");
    assert_eq!(mixed[2].source_url, "https://nhentai.net/g/102/");
    assert_eq!(mixed[3].source_url, "https://nhentai.net/g/101/");

    // 3. Stress test 36 candidates (triggers driftsort partitioning) across multiple orders & locales
    let langs = ["中", "日", "英", ""];
    let mut stress: Vec<FetchedMetadata> = (0u32..36)
        .map(|i| {
            let has_hz = i % 2 == 0;
            let title_jp = if has_hz { "漢字作品標題" } else { "" };
            let lang = langs[(i as usize) % langs.len()];
            let conf = 70u8 + ((i * 7) % 31) as u8;
            make_cand(1000 + i, title_jp, lang, conf)
        })
        .collect();

    for local_lang in ["", "中", "日"] {
        let mut forward = stress.clone();
        sort_candidates_prefer_hanzi(&mut forward, local_lang);

        let mut reversed = stress.clone();
        reversed.reverse();
        sort_candidates_prefer_hanzi(&mut reversed, local_lang);

        let mut rotated = stress.clone();
        rotated.rotate_left(13);
        sort_candidates_prefer_hanzi(&mut rotated, local_lang);

        // Top candidate must be identical across input orderings and never panic
        assert_eq!(forward[0].confidence, reversed[0].confidence);
        assert_eq!(forward[0].confidence, rotated[0].confidence);
        assert!(candidate_has_hanzi(&forward[0]));
    }
    // Also exercise empty and single-element edge cases
    let mut empty: Vec<FetchedMetadata> = Vec::new();
    sort_candidates_prefer_hanzi(&mut empty, "中");
    let mut single = vec![stress.remove(0)];
    sort_candidates_prefer_hanzi(&mut single, "中");
}

#[test]
fn kanojo_saimin_volume_conflict_blocks_vol4_and_ranks_519736_first() {
    let make_nh = |id: u32, title: &str, title_jp: &str, pages: u32, lang: &str| FetchedMetadata {
        title: title.to_string(),
        title_jp: title_jp.to_string(),
        page_count: pages,
        cover_url: String::new(),
        source_url: format!("https://nhentai.net/g/{id}/"),
        source_name: "nhentai".to_string(),
        language_badge: lang.to_string(),
        confidence: 0,
        visual_verified: false,
        tags: Vec::new(),
    };

    let vol4_a = make_nh(
        679121,
        "[Ranshi to Kimi to. (santa)] Kanojo Saimin 4 [Chinese] [Digital]",
        "[乱視と君と。 (santa)] 彼女催眠4 [中国翻訳] [DL版]",
        48,
        "中",
    );
    let vol4_b = make_nh(
        688401,
        "[Ranshi to Kimi to. (santa)] Kanojo Saimin 4 [Chinese]",
        "[乱視と君と。 (santa)] 彼女催眠 4 [中国翻訳]",
        48,
        "中",
    );
    let vol4_c = make_nh(
        678954,
        "[Ranshi to Kimi to. (santa)] Kanojo Saimin 4 [Japanese] [Digital]",
        "[乱視と君と。 (santa)] 彼女催眠4 [DL版]",
        48,
        "日",
    );
    let vol1_true = make_nh(
        519736,
        "[Ranshi to Kimi to. (santa)] Kanojo Saimin [Chinese] [Digital]",
        "[乱視と君と。 (santa)] 彼女催眠 [中国翻訳] [DL版]",
        48,
        "中",
    );

    // Case A: Tier2 local book whose title dropped `1` -> `"Kanojo Saimin"` (no trailing volume)
    let mut pool_no_vol = vec![
        vol4_a.clone(),
        vol4_b.clone(),
        vol4_c.clone(),
        vol1_true.clone(),
    ];
    let ctx_no_vol = MatchContext {
        local_title_norm: &normalize_title("Kanojo Saimin"),
        local_pages: 48,
        local_artists: &["santa".to_string()],
        local_lang: "中",
        hash_matched: false,
    };
    rerank_candidates(&mut pool_no_vol, &ctx_no_vol, &[]);
    assert_eq!(
        pool_no_vol[0].source_url, "https://nhentai.net/g/519736/",
        "#519736 must win over Kanojo Saimin 4 even when local title omits vol 1: {pool_no_vol:?}"
    );
    assert!(pool_no_vol[0].confidence >= 95);
    for wrong in &pool_no_vol[1..] {
        assert!(
            wrong.confidence <= 38,
            "volume 4 candidate must be penalized <= 38 against unnumbered vol 1, got {}",
            wrong.confidence
        );
    }

    // Case B: Raw filename with explicit `彼女催眠 1`
    let mut pool_vol1 = vec![vol4_a, vol4_b, vol4_c, vol1_true];
    let ctx_vol1 = MatchContext {
        local_title_norm: &normalize_title("彼女催眠 1"),
        local_pages: 48,
        local_artists: &["santa".to_string(), "乱視と君と。".to_string()],
        local_lang: "中",
        hash_matched: false,
    };
    rerank_candidates(&mut pool_vol1, &ctx_vol1, &["Kanojo Saimin".to_string()]);
    assert_eq!(pool_vol1[0].source_url, "https://nhentai.net/g/519736/");
    assert!(pool_vol1[0].confidence >= 95);
    assert!(pool_vol1[1].confidence <= 38);
}

#[test]
fn splits_multi_artists_transliterates_kana_and_relaxes_censored_and_fullwidth_queries() {
    use crate::metadata::filename_parser::parse_doujin_filename;

    // 1. Multi-author splitting across `、` `,` `，` `&` `/` `×` ` x ` without breaking `rex` / `x-ration`
    let parsed_multi = parse_doujin_filename("[Circle (shuffle、kozi)] Sample Title.cbz");
    assert_eq!(parsed_multi.artists, vec!["shuffle", "kozi"]);

    let split_mixed = normalize_artists(&[
        "shuffle、kozi".to_string(),
        "alpha / beta".to_string(),
        "gamma×delta".to_string(),
        "one x two".to_string(),
        "x-ration".to_string(),
        "rex".to_string(),
    ]);
    assert_eq!(
        split_mixed,
        vec![
            "shuffle", "kozi", "alpha", "beta", "gamma", "delta", "one", "two", "x-ration", "rex"
        ]
    );

    let sq_multi = build_nhentai_structured_queries(&["shuffle、kozi".to_string()], None, 32);
    assert!(
        sq_multi.iter().any(|q| q.starts_with("artist:shuffle ")),
        "expected artist:shuffle in {sq_multi:?}"
    );
    assert!(
        sq_multi.iter().any(|q| q.starts_with("artist:kozi ")),
        "expected artist:kozi in {sq_multi:?}"
    );

    // 2. Pure-Rust Kana -> Hepburn Romaji transliteration
    assert_eq!(kana_to_romaji("きょくちょ").as_deref(), Some("kyokucho"));
    assert_eq!(kana_to_romaji("ビフィダス").as_deref(), Some("bifidasu"));
    assert_eq!(
        kana_to_romaji("むなしむじょう").as_deref(),
        Some("munashimujou")
    );
    assert!(
        kana_to_romaji_variants("むなしむじょう")
            .iter()
            .any(|v| v == "munashimujo")
    );
    assert!(
        kana_to_romaji_variants("うなっち")
            .iter()
            .any(|v| v == "unacchi")
    );
    // Mixed Kanji cannot be blindly transliterated
    assert_eq!(kana_to_romaji("黒ごま製造工場"), None);
    // Pure ASCII returns None (no Kana present)
    assert_eq!(kana_to_romaji("santa"), None);

    let sq_kana = build_nhentai_structured_queries(&["きょくちょ".to_string()], None, 28);
    assert!(
        sq_kana.iter().any(|q| q.starts_with("きょくちょ ")),
        "kana artist without DB alias must include raw Japanese artist+pages recall: {sq_kana:?}"
    );
    assert!(
        sq_kana.iter().any(|q| q.starts_with("artist:kyokucho ")),
        "kana artist without DB alias must also include Hepburn romaji recall: {sq_kana:?}"
    );

    // 3. Fullwidth normalization & censored placeholder clean-segment relaxation
    assert_eq!(normalize_fullwidth_text("ＱＰ！　１２３"), "QP! 123");
    assert_eq!(sanitize_nhentai_text_query("ＱＰ！おま●こ"), "QP おま こ");
    assert_eq!(
        extract_censored_clean_segment("おま●こには勝てなかったよ").as_deref(),
        Some("こには勝てなかったよ")
    );
    assert_eq!(extract_censored_clean_segment("普通のタイトル"), None);
}

#[test]
fn fuzzy_idf_reranker_is_strictly_ordered_and_blocks_same_artist_false_positives() {
    let make = |id: u32, title: &str, title_jp: &str, pages: u32, visual: bool| FetchedMetadata {
        title: title.to_string(),
        title_jp: title_jp.to_string(),
        page_count: pages,
        cover_url: String::new(),
        source_url: format!("https://nhentai.net/g/{id}/"),
        source_name: "nhentai".to_string(),
        language_badge: "中".to_string(),
        confidence: if visual { 94 } else { 0 },
        visual_verified: visual,
        tags: vec![TagInput::new(TagNamespace::Artist, "kyokucho")],
    };

    // Pool with 3 different works by the same artist (`kyokucho`) and same page count (36p)
    let base_pool = vec![
        make(
            101,
            "Different Work Alpha",
            "[きょくちょ] 全然別の作品A [中国翻訳]",
            36,
            false,
        ),
        make(
            102,
            "Different Work Beta",
            "[きょくちょ] 全然別の作品B [中国翻訳]",
            36,
            false,
        ),
        make(
            103,
            "Zecchou Miki-chan",
            "[きょくちょ] 絶頂❤ミキちゃん [中国翻訳] [DL版]",
            36,
            false,
        ),
        make(
            104,
            "Zecchou Miki-chan 2",
            "[きょくちょ] 絶頂❤ミキちゃん 2 [中国翻訳]",
            36,
            false,
        ),
    ];

    let ctx = MatchContext {
        local_title_norm: &normalize_title("絕頂❤ミキちゃん"),
        local_pages: 36,
        local_artists: &["きょくちょ".to_string()],
        local_lang: "中",
        hash_matched: false,
    };

    // Verify permutation invariance (strict total order)
    let mut forward = base_pool.clone();
    rerank_candidates(&mut forward, &ctx, &[]);
    let mut reversed = base_pool;
    reversed.reverse();
    rerank_candidates(&mut reversed, &ctx, &[]);

    assert_eq!(forward[0].source_url, "https://nhentai.net/g/103/");
    assert_eq!(reversed[0].source_url, "https://nhentai.net/g/103/");
    assert!(forward[0].confidence >= 95);

    // Same artist + same pages + different title MUST stay <= 45 (never auto-accepted)
    for other in &forward[1..] {
        assert!(
            other.confidence <= 45,
            "same artist different work/vol must be capped <= 45, got {} for {}",
            other.confidence,
            other.source_url
        );
    }

    // Visual cover verification boosts & ranks visual match above text-only close match
    let mut vis_pool = vec![
        make(201, "Exact Text Only", "完全一致標題", 36, false),
        make(202, "Translated Edition", "完全一致標題", 36, true),
    ];
    vis_pool[0].confidence = 92;
    vis_pool[1].confidence = 92;
    sort_candidates_prefer_hanzi(&mut vis_pool, "中");
    assert_eq!(vis_pool[0].source_url, "https://nhentai.net/g/202/");
    assert!(vis_pool[0].visual_verified);

    // Same-artist light-novel template titles with different subjects must NOT false-match
    let template_wrong = FetchedMetadata {
        title: "Yuusha no Ore ga Teikyuu Futanari Monster ni Makeru Wake ga Nai!".to_string(),
        title_jp: "[まるちぃず (るんるん)] 勇者の俺が低級ふたなりモンスターに負ける訳がない! [中国翻訳] [DL版]".to_string(),
        page_count: 13,
        cover_url: String::new(),
        source_url: "https://nhentai.net/g/304007/".to_string(),
        source_name: "nhentai".to_string(),
        language_badge: "中".to_string(),
        confidence: 0,
        visual_verified: false,
        tags: vec![TagInput::new(TagNamespace::Artist, "runrun")],
    };
    let s_template = score_candidate_detailed(
        &template_wrong,
        &MatchContext {
            local_title_norm: &normalize_title(
                "王子の僕がふたなりサキュバスなんかに負ける訳がない!",
            ),
            local_pages: 13,
            local_artists: &["るんるん".to_string(), "まるちぃず".to_string()],
            local_lang: "中",
            hash_matched: false,
        },
    );
    assert!(
        s_template <= 45,
        "different book sharing light-novel template suffix must stay <= 45, got {s_template}"
    );

    // Reordered words of the SAME book (`東方陵辱25 霊夢野外緊縛フルカラー` vs `東方陵辱フルカラー25霊夢野外緊縛`)
    // must still pass cleanly via fuzzy N-gram similarity
    let reordered_right = FetchedMetadata {
        title: "Touhou ryoujoku 25".to_string(),
        title_jp:
            "[ナギヤマスギ (那岐山)] 東方陵辱フルカラー25霊夢野外緊縛 (東方Project) [无毒汉化组]"
                .to_string(),
        page_count: 19,
        cover_url: String::new(),
        source_url: "https://nhentai.net/g/120267/".to_string(),
        source_name: "nhentai".to_string(),
        language_badge: "中".to_string(),
        confidence: 0,
        visual_verified: false,
        tags: Vec::new(),
    };
    let s_reordered = score_candidate_detailed(
        &reordered_right,
        &MatchContext {
            local_title_norm: &normalize_title("東方陵辱25 霊夢野外緊縛フルカラー"),
            local_pages: 19,
            local_artists: &["那岐山".to_string()],
            local_lang: "中",
            hash_matched: false,
        },
    );
    assert!(
        s_reordered >= 80,
        "reordered words of same book should score >= 80, got {s_reordered}"
    );
}
