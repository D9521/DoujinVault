//! Integration tests for SQLite 20k benchmark, taxonomy queries, custom sources, and settings persistence.

use doujinvault_core::db::Database;
use doujinvault_core::db::query::SearchQuery;
use doujinvault_core::model::{
    AppSettings, BatchIntervalPreset, BookFormat, CardDensity, CoverFit, EdgeSensitivity,
    LibraryScope, ProxyMode, ReaderResizeFilter, ReaderSharpenLevel, ReadingDirection,
    RendererBackend, SortOrder, TagNamespace, TaxonomyCategory, TaxonomySort, ThumbQualityPreset,
    TitleDisplayMode, ViewMode,
};
use std::time::Instant;

#[test]
fn benchmark_20000_books_sqlite_tag_filter_under_30ms() {
    let db = Database::open_in_memory().unwrap();
    let seed_start = Instant::now();
    db.seed_benchmark_library(20_000).unwrap();
    let seed_ms = seed_start.elapsed().as_secs_f64() * 1000.0;

    let q = SearchQuery::parse(
        "female:眼鏡 artist:artist_000 -male:yaoi language:中文",
        LibraryScope::All,
        SortOrder::ImportedDesc,
    );
    let _ = db.query_books(&q, 60, 0).unwrap();

    let t0 = Instant::now();
    let (rows, total) = db.query_books(&q, 60, 0).unwrap();
    let elapsed_ms = t0.elapsed().as_secs_f64() * 1000.0;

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
fn taxonomy_directory_custom_sources_and_not_found_workflow() {
    let mut db = Database::open_in_memory().unwrap();
    db.seed_benchmark_library(120).unwrap();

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

    let detail = db.get_book_detail(1).unwrap();
    assert!(detail.tags.iter().all(|t| t.book_count > 0));

    db.mark_book_nh_not_found(1, true).unwrap();
    let stats = db.get_stats().unwrap();
    assert_eq!(stats.not_found_books, 1);
    let nf_q = SearchQuery::parse("", LibraryScope::NotFoundOnNhentai, SortOrder::ImportedDesc);
    let (nf_books, nf_total) = db.query_books(&nf_q, 50, 0).unwrap();
    assert_eq!(nf_total, 1);
    assert_eq!(nf_books[0].id, 1);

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

    let online_unmatched = db.list_unmatched_books().unwrap();
    assert_eq!(online_unmatched.len(), 1);
    assert_eq!(online_unmatched[0].id, id2);

    let stats = db.get_stats().unwrap();
    assert_eq!(stats.unmatched_books, 2);
    assert_eq!(stats.pending_unmatched_books, 1);
    assert_eq!(stats.not_found_books, 1);

    let not_found_list = db.list_nh_not_found_books().unwrap();
    assert_eq!(not_found_list.len(), 1);
    assert_eq!(not_found_list[0].id, id1);

    assert_eq!(
        db.list_unmatched_books_including_not_found().unwrap().len(),
        2
    );
}

#[test]
fn proxy_mode_settings_persist_and_migrate_legacy_proxy_url() {
    let mut db = Database::open_in_memory().unwrap();
    let initial = db.load_settings().unwrap();
    assert_eq!(initial.proxy_mode, ProxyMode::System);
    assert!(initial.proxy_url.is_empty());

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
    assert_eq!(
        loaded_legacy.title_display_mode,
        TitleDisplayMode::OriginalFilename
    );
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

    let mut db = Database::open_in_memory().unwrap();
    let custom = AppSettings {
        auto_scan_on_startup: true,
        watch_library_folders: true,
        card_density: CardDensity::Spacious,
        cover_fit: CoverFit::Contain,
        default_sort_order: SortOrder::RatingDesc,
        default_sort_asc: true,
        title_display_mode: TitleDisplayMode::PreferJapanese,
        thumb_quality: ThumbQualityPreset::UltraHd,
        ui_font_family: "Microsoft YaHei".to_string(),
        ui_font_scale: doujinvault_core::model::UiFontScale::Comfortable,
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
        reader_show_corner_page: false,
        reader_strip_width_px: 1350,
        reader_slideshow_secs: 8,
        offline_db_path: r"D:\meta\api_dump.sqlite".to_string(),
        eh_translation_path: r"D:\meta\db.text.json".to_string(),
        nhentai_api_key: "nh_live_test_key".to_string(),
        saucenao_api_key: "sn_live_test_key".to_string(),
        proxy_mode: ProxyMode::Direct,
        proxy_url: String::new(),
        batch_interval_preset: BatchIntervalPreset::Conservative,
        auto_fallback_ehentai: false,
        lan_server_enabled: true,
        lan_server_port: 9090,
        lan_server_bind_lan: true,
        lan_server_token: "test_secret_token_42".to_string(),
    };
    db.save_settings(&custom).unwrap();
    let roundtrip = db.load_settings().unwrap();
    assert_eq!(roundtrip, custom);
    assert_eq!(roundtrip.clamped_cache_bytes(), 1024 * 1024 * 1024);
    assert_eq!(roundtrip.clamped_preload_pages(), 4);
}
