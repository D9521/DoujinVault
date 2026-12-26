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
