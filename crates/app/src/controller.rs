//! Application controller bridging Slint UI callbacks with `doujinvault-core`
//! and background `std::thread` workers (zero polling, zero `tokio`).

use crate::models::{BookGridRowModel, DetailThumbRowModel, StripPageModel, decoded_to_slint_image};
use crate::ui_helpers::{
    build_collection_rows, build_editor_suggestion_rows, build_editor_tag_groups,
    build_grouped_tags, build_taxonomy_rows, feedback_to_int, format_bytes, format_tag_token,
    format_unix_date, mode_from_int, mode_to_int, tag_to_chip,
};
use crate::win_platform;
use crate::workers::{
    DetailThumbEvent, DetailThumbRequest, ReaderCommand, ReaderEvent, spawn_detail_thumb_worker,
    spawn_reader_worker, spawn_thumb_worker,
};
use crate::{
    AutocompleteItem, CandidateItem, CollectionItem, CustomSourceItem, LibraryRootItem, MainWindow,
    TagChipData,
};
use crossbeam_channel::Sender;
use doujinvault_core::cache::{
    GenerationCounter, PageCache, ReaderRenderConfig, ThumbCache, compute_detail_cover_width,
    compute_detail_page_thumb_width, compute_grid_thumb_decode_width, compute_reader_page_layout,
    plan_preload_indices_with_ahead,
};
use doujinvault_core::db::query::SearchQuery;
use doujinvault_core::db::{Database, UnmatchedBookRow};
use doujinvault_core::metadata::batch_matcher::{
    BatchMode, BatchRunOptions, LiveMetadataProvider, read_last_summary_from_log,
    run_online_batch_match_with_options,
};
use doujinvault_core::metadata::editor::{
    build_tag_suggestions, extract_draft_from_filename, format_tags_for_batch_text,
    language_badge_to_choice_index, parse_tag_entries, resolve_language_badge_choice,
};
use doujinvault_core::metadata::eh_translation::load_eh_translation_file;
use doujinvault_core::metadata::filename_parser::{normalize_title, parse_doujin_filename};
use doujinvault_core::metadata::offline_db::run_offline_batch_match;
use doujinvault_core::metadata::online_fetcher::{
    FetchedMetadata, OnlineFetchConfig, extract_nhentai_id, fetch_by_reference,
    search_custom_source, search_ehentai_candidates_with_options,
    smart_search_nhentai_with_aliases, test_network_connectivity,
};
use doujinvault_core::metadata::proxy::{describe_system_proxy, validate_proxy_settings};
use doujinvault_core::model::{
    AppSettings, BatchIntervalPreset, CardDensity, CoverFit, EdgeSensitivity, LibraryScope,
    MetadataStatus, ProxyMode, ReaderResizeFilter, ReaderSharpenLevel, ReadingDirection,
    RendererBackend, SortOrder, TagInput, TagNamespace, TaxonomyCategory, TaxonomySort,
    ThumbQualityPreset, TitleDisplayMode, ViewMode,
};
use doujinvault_core::reader_nav::{
    NavAction, ReaderNavigator, ScrollAnchor, ViewportMetrics, compute_double_page_target,
    should_show_double_spread,
};
use doujinvault_core::scanner::{
    RebuildThumbsProgress, ScanProgress, batch_rename_zip_to_cbz, cleanup_orphan_thumbnails,
    compute_thumb_cache_stats, rebuild_thumbnails, scan_library_roots_with_quality,
};
use slint::{ComponentHandle, Image, ModelRc, VecModel, Weak};
use std::cell::RefCell;
use std::collections::HashMap;
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::Instant;

const LAST_BATCH_SUMMARY_KEY: &str = "last_batch_summary";
const LAST_BATCH_KIND_KEY: &str = "last_batch_status_kind";

thread_local! {
    static CONTROLLER: RefCell<Option<Rc<RefCell<AppController>>>> = const { RefCell::new(None) };
}

fn with_controller(f: impl FnOnce(&mut AppController)) {
    CONTROLLER.with(|slot| {
        if let Some(rc) = slot.borrow().as_ref().cloned()
            && let Ok(mut ctrl) = rc.try_borrow_mut()
        {
            f(&mut ctrl);
        }
    });
}

fn format_panic_payload(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "未知內部異常".to_string()
    }
}

fn resolve_detail_search_inputs(
    detail: &doujinvault_core::model::BookDetail,
) -> (String, Vec<String>, String) {
    let mut title = detail.title.clone();
    let mut artists: Vec<String> = detail
        .tags
        .iter()
        .filter(|t| matches!(t.namespace, TagNamespace::Artist | TagNamespace::Group))
        .map(|t| t.name.clone())
        .collect();
    let mut lang_badge = detail
        .tags
        .iter()
        .find_map(|t| {
            if t.namespace == TagNamespace::Language {
                match t.name.as_str() {
                    "chinese" => Some("中".to_string()),
                    "english" => Some("英".to_string()),
                    "japanese" => Some("日".to_string()),
                    "korean" => Some("韓".to_string()),
                    _ => None,
                }
            } else {
                None
            }
        })
        .unwrap_or_default();

    if matches!(
        detail.metadata_status,
        MetadataStatus::Tier0 | MetadataStatus::Unmatched
    ) && !detail.raw_filename.trim().is_empty()
    {
        let parsed = parse_doujin_filename(&detail.raw_filename);
        if !parsed.title.trim().is_empty() {
            title = parsed.title;
        }
        let mut seen: std::collections::HashSet<String> =
            artists.iter().map(|a| a.to_ascii_lowercase()).collect();
        for a in parsed.artists.into_iter().chain(parsed.group) {
            if seen.insert(a.to_ascii_lowercase()) {
                artists.push(a);
            }
        }
        if lang_badge.is_empty() && !parsed.language_badge.is_empty() {
            lang_badge = parsed.language_badge;
        }
    }

    (title, artists, lang_badge)
}

struct ReaderSession {
    active_book_id: Option<i64>,
    page_count: usize,
    current_page: usize,
    view_mode: ViewMode,
    zoom: f32,
    pan_x: f32,
    viewport_w: f32,
    viewport_h: f32,
    dpi_scale: f32,
    content_w: f32,
    content_h: f32,
    navigator: ReaderNavigator,
    pending_anchor: ScrollAnchor,
    pending_anchor_applied: bool,
    pending_strip_target: Option<usize>,
    last_programmatic_strip_y: Option<f32>,
    suppress_strip_scroll_events: bool,
    started_at: Instant,
    is_fullscreen: bool,
    last_render_config: ReaderRenderConfig,
}

impl ReaderSession {
    fn new(settings: &AppSettings, initial_dpi: f32) -> Self {
        let dpi = initial_dpi.clamp(0.5, 4.0);
        let initial_cfg = ReaderRenderConfig::new(
            1360.0,
            860.0,
            dpi,
            settings.default_view_mode,
            1.0,
            settings.double_page_single_cover,
            settings.reader_resize_filter,
            settings.reader_upscale_small_pages,
            settings.reader_sharpen,
        );
        Self {
            active_book_id: None,
            page_count: 1,
            current_page: 0,
            view_mode: settings.default_view_mode,
            zoom: 1.0,
            pan_x: 0.0,
            viewport_w: 1360.0,
            viewport_h: 860.0,
            dpi_scale: dpi,
            content_w: 1000.0,
            content_h: 1400.0,
            navigator: ReaderNavigator::new(settings.edge_sensitivity),
            pending_anchor: ScrollAnchor::Top,
            pending_anchor_applied: false,
            pending_strip_target: None,
            last_programmatic_strip_y: None,
            suppress_strip_scroll_events: false,
            started_at: Instant::now(),
            is_fullscreen: false,
            last_render_config: initial_cfg,
        }
    }

    fn now_ms(&self) -> u64 {
        self.started_at.elapsed().as_millis() as u64
    }

    fn metrics(&self) -> ViewportMetrics {
        ViewportMetrics::new(self.content_h, self.viewport_h)
    }
}

pub struct AppController {
    win: Weak<MainWindow>,
    data_dir: PathBuf,
    db_path: PathBuf,
    thumbs_dir: PathBuf,
    db: Database,
    settings: AppSettings,
    translation_dict: Option<Arc<HashMap<(TagNamespace, String), String>>>,

    // View A: Library
    search_text: String,
    scope: LibraryScope,
    sort: SortOrder,
    last_grid_width: i32,
    is_scanning: bool,
    batch_cancel: Option<Arc<AtomicBool>>,
    thumb_rebuild_cancel: Option<Arc<AtomicBool>>,
    grid_model: Rc<BookGridRowModel>,
    thumb_cache: Arc<Mutex<ThumbCache>>,

    // View D: Taxonomy Directory
    taxonomy_category: TaxonomyCategory,
    taxonomy_sort: TaxonomySort,
    taxonomy_filter: String,

    // View B: Detail
    detail_book_id: Option<i64>,
    detail_file_path: Option<PathBuf>,
    detail_title: String,
    detail_source_url: String,
    detail_prev_book_id: Option<i64>,
    detail_next_book_id: Option<i64>,
    detail_gen: u64,
    detail_thumb_model: Rc<DetailThumbRowModel>,
    detail_thumb_tx: Sender<DetailThumbRequest>,
    pending_candidates: Vec<FetchedMetadata>,
    editor_tags: Vec<TagInput>,
    editor_ns: TagNamespace,
    editor_tag_query: String,
    editor_raw_filename: String,

    // View C: Reader
    page_cache: Arc<Mutex<PageCache>>,
    reader_gen: Arc<GenerationCounter>,
    reader_tx: Sender<ReaderCommand>,
    strip_model: Rc<StripPageModel>,
    strip_render_config: Arc<Mutex<ReaderRenderConfig>>,
    reader: ReaderSession,

    // Timers (toast auto-dismiss, live search debounce, startup auto-scan, reader 1:1 rerender & strip scroll sync)
    toast_timer: slint::Timer,
    search_debounce_timer: slint::Timer,
    startup_scan_timer: slint::Timer,
    reader_rerender_timer: slint::Timer,
    strip_scroll_timer: slint::Timer,
}

pub fn init_and_bind(window: &MainWindow, data_dir: PathBuf) -> anyhow::Result<()> {
    std::fs::create_dir_all(&data_dir)?;
    let db_path = data_dir.join("doujinvault.sqlite");
    let thumbs_dir = data_dir.join("thumbs");
    std::fs::create_dir_all(&thumbs_dir)?;

    let db = Database::open(&db_path)?;
    let settings = db.load_settings()?;
    let translation_dict = if !settings.eh_translation_path.trim().is_empty() {
        load_eh_translation_file(&PathBuf::from(&settings.eh_translation_path))
            .ok()
            .map(Arc::new)
    } else {
        None
    };

    let thumb_cache = Arc::new(Mutex::new(ThumbCache::new(ThumbCache::DEFAULT_CAPACITY)));
    let page_cache = Arc::new(Mutex::new(PageCache::new(settings.clamped_cache_bytes())));
    let reader_gen = Arc::new(GenerationCounter::new());

    let thumb_tx = spawn_thumb_worker(
        thumbs_dir.clone(),
        Arc::clone(&thumb_cache),
        |book_id| {
            let _ = slint::invoke_from_event_loop(move || {
                with_controller(|ctrl| ctrl.grid_model.on_thumb_ready(book_id));
            });
        },
    );

    let detail_thumb_tx = spawn_detail_thumb_worker(|event| {
        let _ = slint::invoke_from_event_loop(move || {
            with_controller(|ctrl| match event {
                DetailThumbEvent::CoverReady { book_gen, image } => {
                    if ctrl.detail_gen == book_gen
                        && let Some(win) = ctrl.win.upgrade()
                    {
                        win.set_detail_cover(decoded_to_slint_image(&image));
                    }
                }
                DetailThumbEvent::PageReady {
                    book_gen,
                    page_index,
                    image,
                } => {
                    ctrl.detail_thumb_model
                        .on_page_thumb_ready(book_gen, page_index, image);
                }
            });
        });
    });

    let reader_tx = spawn_reader_worker(
        Arc::clone(&page_cache),
        Arc::clone(&reader_gen),
        |event| {
            let _ = slint::invoke_from_event_loop(move || {
                with_controller(|ctrl| ctrl.handle_reader_event(event));
            });
        },
    );

    let grid_model = BookGridRowModel::new(Arc::clone(&thumb_cache), thumb_tx);
    grid_model.set_prefer_jp_title(settings.title_display_mode == TitleDisplayMode::PreferJapanese);
    let initial_dpi = window.window().scale_factor();
    grid_model.set_decode_width(compute_grid_thumb_decode_width(
        settings.card_density.target_card_width() as u32,
        initial_dpi,
    ));
    let detail_thumb_model = DetailThumbRowModel::new(detail_thumb_tx.clone());
    detail_thumb_model.set_decode_width(compute_detail_page_thumb_width(190, initial_dpi));
    let strip_model = StripPageModel::new(Arc::clone(&page_cache));
    strip_model.set_active(false);
    let reader_session = ReaderSession::new(&settings, initial_dpi);
    let strip_render_config = Arc::new(Mutex::new(reader_session.last_render_config));
    {
        let reader_tx_clone = reader_tx.clone();
        let reader_gen_clone = Arc::clone(&reader_gen);
        let strip_cfg_clone = Arc::clone(&strip_render_config);
        strip_model.set_requester(move |page_idx| {
            let gen_id = reader_gen_clone.current();
            let mut cfg = strip_cfg_clone
                .lock()
                .map(|g| *g)
                .unwrap_or_default();
            cfg.view_mode = ViewMode::VerticalStrip;
            let _ = reader_tx_clone.send(ReaderCommand::LoadPages {
                pinned_page: page_idx,
                plan: vec![page_idx],
                render_config: cfg,
                force_solo_page: None,
                gen_id,
            });
        });
    }

    window.set_grid_rows(ModelRc::from(grid_model.clone()));
    window.set_detail_thumb_rows(ModelRc::from(detail_thumb_model.clone()));
    window.set_reader_strip_pages(ModelRc::from(strip_model.clone()));
    window.set_reader_dpi_scale(initial_dpi.clamp(0.5, 4.0));
    window.set_library_card_density(settings.card_density.to_index());
    window.set_library_cover_fit(settings.cover_fit.to_index());
    window.set_sort_order(settings.default_sort_order.to_index());

    let initial_sort = settings.default_sort_order;
    let auto_scan = settings.auto_scan_on_startup;
    let controller = Rc::new(RefCell::new(AppController {
        win: window.as_weak(),
        data_dir,
        db_path,
        thumbs_dir,
        db,
        settings,
        translation_dict,
        search_text: String::new(),
        scope: LibraryScope::All,
        sort: initial_sort,
        last_grid_width: 1120,
        is_scanning: false,
        batch_cancel: None,
        thumb_rebuild_cancel: None,
        grid_model,
        thumb_cache,
        taxonomy_category: TaxonomyCategory::Tags,
        taxonomy_sort: TaxonomySort::Popular,
        taxonomy_filter: String::new(),
        detail_book_id: None,
        detail_file_path: None,
        detail_title: String::new(),
        detail_source_url: String::new(),
        detail_prev_book_id: None,
        detail_next_book_id: None,
        detail_gen: 0,
        detail_thumb_model,
        detail_thumb_tx,
        pending_candidates: Vec::new(),
        editor_tags: Vec::new(),
        editor_ns: TagNamespace::Female,
        editor_tag_query: String::new(),
        editor_raw_filename: String::new(),
        page_cache,
        reader_gen,
        reader_tx,
        strip_model,
        strip_render_config,
        reader: reader_session,
        toast_timer: slint::Timer::default(),
        search_debounce_timer: slint::Timer::default(),
        startup_scan_timer: slint::Timer::default(),
        reader_rerender_timer: slint::Timer::default(),
        strip_scroll_timer: slint::Timer::default(),
    }));

    CONTROLLER.with(|slot| {
        *slot.borrow_mut() = Some(controller);
    });

    bind_callbacks(window);
    with_controller(|ctrl| {
        ctrl.apply_grid_layout(ctrl.last_grid_width);
        ctrl.refresh_sidebar();
        ctrl.refresh_library();
        ctrl.sync_settings_to_ui();
        ctrl.restore_last_batch_status();
        if auto_scan
            && ctrl
                .db
                .list_library_roots()
                .map(|r| !r.is_empty())
                .unwrap_or(false)
        {
            ctrl.startup_scan_timer.start(
                slint::TimerMode::SingleShot,
                std::time::Duration::from_millis(350),
                || {
                    with_controller(|c| c.start_background_scan());
                },
            );
        }
    });

    Ok(())
}

fn bind_callbacks(window: &MainWindow) {
    // ── View A: Library ──────────────────────────────────────────────────────
    window.on_search_edited(|text| {
        with_controller(|ctrl| ctrl.on_search_edited(&text));
    });
    window.on_search_submitted(|text| {
        with_controller(|ctrl| {
            ctrl.search_text = text.to_string();
            ctrl.refresh_library();
        });
    });
    window.on_autocomplete_selected(|token| {
        with_controller(|ctrl| ctrl.apply_autocomplete_token(&token));
    });
    window.on_set_sort_order(|idx| {
        with_controller(|ctrl| ctrl.set_sort_order(idx));
    });
    window.on_reset_to_home(|| {
        with_controller(|ctrl| ctrl.reset_to_home());
    });
    window.on_set_scope(|scope_kind, col_id| {
        with_controller(|ctrl| ctrl.set_scope(scope_kind, col_id as i64));
    });
    window.on_open_taxonomy(|cat_idx| {
        with_controller(|ctrl| ctrl.open_taxonomy(TaxonomyCategory::from_index(cat_idx)));
    });
    window.on_open_random_book(|| {
        with_controller(|ctrl| {
            if let Ok(Some(id)) = ctrl.db.get_random_book_id() {
                ctrl.open_book_detail(id);
            } else {
                ctrl.show_toast("書庫內尚無本子可隨機推薦");
            }
        });
    });
    window.on_trigger_scan(|| {
        with_controller(|ctrl| ctrl.start_background_scan());
    });
    window.on_toggle_batch_match(|| {
        with_controller(|ctrl| ctrl.toggle_batch_smart_match());
    });
    window.on_batch_match_not_found(|| {
        with_controller(|ctrl| ctrl.start_ehentai_batch_for_not_found());
    });
    window.on_retry_smart_match_not_found(|| {
        with_controller(|ctrl| ctrl.start_smart_retry_for_not_found());
    });
    window.on_dismiss_batch_status(|| {
        with_controller(|ctrl| ctrl.dismiss_batch_status());
    });
    window.on_open_batch_log(|| {
        with_controller(|ctrl| ctrl.open_batch_log());
    });
    window.on_copy_batch_status(|| {
        with_controller(|ctrl| ctrl.copy_batch_status());
    });
    window.on_open_book(|id| {
        with_controller(|ctrl| ctrl.open_book_detail(id as i64));
    });
    window.on_toggle_favorite(|id| {
        with_controller(|ctrl| ctrl.toggle_favorite(id as i64));
    });
    window.on_create_collection(|name| {
        with_controller(|ctrl| {
            if let Err(e) = ctrl.db.create_collection(&name) {
                ctrl.show_toast(&format!("建立收藏夾失敗：{e}"));
            } else {
                ctrl.refresh_sidebar();
            }
        });
    });
    window.on_rename_collection(|id, name| {
        with_controller(|ctrl| {
            if let Err(e) = ctrl.db.rename_collection(id as i64, &name) {
                ctrl.show_toast(&format!("重新命名失敗：{e}"));
            } else {
                ctrl.refresh_sidebar();
            }
        });
    });
    window.on_delete_collection(|id| {
        with_controller(|ctrl| {
            let cid = id as i64;
            let _ = ctrl.db.delete_collection(cid);
            if ctrl.scope == LibraryScope::Collection(cid) {
                ctrl.scope = LibraryScope::All;
            }
            ctrl.refresh_sidebar();
            ctrl.refresh_library();
        });
    });
    window.on_quick_tag_clicked(|ns, name| {
        with_controller(|ctrl| ctrl.apply_tag_filter(&ns, &name, 0));
    });
    window.on_grid_width_changed(|w| {
        with_controller(|ctrl| ctrl.apply_grid_layout(w));
    });

    // ── View D: Taxonomy Directory ───────────────────────────────────────────
    window.on_taxonomy_go_back(|| {
        with_controller(|ctrl| {
            if let Some(win) = ctrl.win.upgrade() {
                win.set_active_view(0);
            }
        });
    });
    window.on_taxonomy_select_category(|cat_idx| {
        with_controller(|ctrl| {
            ctrl.taxonomy_category = TaxonomyCategory::from_index(cat_idx);
            ctrl.refresh_taxonomy_view();
        });
    });
    window.on_taxonomy_set_sort(|mode| {
        with_controller(|ctrl| {
            ctrl.taxonomy_sort = if mode == 1 {
                TaxonomySort::Alpha
            } else {
                TaxonomySort::Popular
            };
            ctrl.refresh_taxonomy_view();
        });
    });
    window.on_taxonomy_filter_changed(|text| {
        with_controller(|ctrl| {
            ctrl.taxonomy_filter = text.to_string();
            ctrl.refresh_taxonomy_view();
        });
    });
    window.on_taxonomy_tag_selected(|ns, name| {
        with_controller(|ctrl| ctrl.apply_tag_filter(&ns, &name, 0));
    });

    // ── View B: Detail ───────────────────────────────────────────────────────
    window.on_detail_go_back(|| {
        with_controller(|ctrl| ctrl.close_detail_to_library());
    });
    window.on_detail_navigate_prev(|| {
        with_controller(|ctrl| {
            if let Some(prev_id) = ctrl.detail_prev_book_id {
                ctrl.open_book_detail(prev_id);
            }
        });
    });
    window.on_detail_navigate_next(|| {
        with_controller(|ctrl| {
            if let Some(next_id) = ctrl.detail_next_book_id {
                ctrl.open_book_detail(next_id);
            }
        });
    });
    window.on_detail_copy_title(|| {
        with_controller(|ctrl| {
            let title = ctrl.detail_title.clone();
            ctrl.copy_text_with_toast(&title, "作品標題");
        });
    });
    window.on_detail_copy_text(|text, label| {
        with_controller(|ctrl| ctrl.copy_text_with_toast(&text, &label));
    });
    window.on_detail_copy_all_info(|| {
        with_controller(|ctrl| ctrl.copy_detail_all_info());
    });
    window.on_detail_copy_tag_group(|group_label| {
        with_controller(|ctrl| ctrl.copy_detail_tag_group(&group_label));
    });
    window.on_detail_open_source_url(|| {
        with_controller(|ctrl| {
            if ctrl.detail_source_url.is_empty() {
                return;
            }
            if !win_platform::open_external_url(&ctrl.detail_source_url) {
                ctrl.show_toast("無法開啟來源網址（僅支援 http:// 或 https://）");
            }
        });
    });
    window.on_detail_start_reading(|page| {
        with_controller(|ctrl| ctrl.open_reader_at_page(page.max(0) as usize));
    });
    window.on_detail_set_rating(|rating| {
        with_controller(|ctrl| ctrl.set_detail_rating(rating.clamp(0, 5) as u8));
    });
    window.on_detail_toggle_collection(|col_id| {
        with_controller(|ctrl| ctrl.toggle_detail_collection(col_id as i64));
    });
    window.on_detail_open_folder(|| {
        with_controller(|ctrl| {
            if let Some(path) = &ctrl.detail_file_path {
                win_platform::reveal_in_explorer(path);
            }
        });
    });
    window.on_detail_tag_clicked(|ns, name, mode| {
        with_controller(|ctrl| ctrl.apply_tag_filter(&ns, &name, mode));
    });
    window.on_detail_import_url(|url| {
        with_controller(|ctrl| ctrl.start_online_import(&url));
    });
    window.on_detail_auto_search(|| {
        with_controller(|ctrl| ctrl.start_nhentai_smart_search());
    });
    window.on_detail_search_ehentai(|| {
        with_controller(|ctrl| ctrl.start_ehentai_search());
    });
    window.on_detail_search_third_party(|| {
        with_controller(|ctrl| ctrl.start_custom_sources_search());
    });
    window.on_detail_apply_candidate(|idx| {
        with_controller(|ctrl| ctrl.apply_online_candidate(idx as usize));
    });
    window.on_detail_close_candidates(|| {
        with_controller(|ctrl| {
            if let Some(win) = ctrl.win.upgrade() {
                win.set_detail_show_candidates(false);
            }
        });
    });
    window.on_detail_open_manual_editor(|| {
        with_controller(|ctrl| ctrl.open_manual_tag_editor());
    });
    window.on_detail_editor_select_namespace(|ns_idx| {
        with_controller(|ctrl| ctrl.editor_select_namespace(ns_idx));
    });
    window.on_detail_editor_tag_input_changed(|txt| {
        with_controller(|ctrl| ctrl.editor_on_tag_input_changed(&txt));
    });
    window.on_detail_editor_add_tag(|txt| {
        with_controller(|ctrl| ctrl.editor_add_tags_from_input(&txt));
    });
    window.on_detail_editor_pick_suggestion(|ns, name| {
        with_controller(|ctrl| ctrl.editor_pick_suggestion(&ns, &name));
    });
    window.on_detail_editor_remove_tag(|ns, name| {
        with_controller(|ctrl| ctrl.editor_remove_tag(&ns, &name));
    });
    window.on_detail_editor_toggle_batch_mode(|to_batch, batch_txt| {
        with_controller(|ctrl| ctrl.editor_toggle_batch_mode(to_batch, &batch_txt));
    });
    window.on_detail_editor_parse_filename(|| {
        with_controller(|ctrl| ctrl.editor_parse_from_filename());
    });
    window.on_detail_save_manual_metadata(|title, title_jp, source_url, lang_idx, batch_mode, batch_txt| {
        with_controller(|ctrl| {
            ctrl.save_manual_metadata(&title, &title_jp, &source_url, lang_idx, batch_mode, &batch_txt);
        });
    });
    window.on_detail_scrolled(|scroll_y, visible_h, grid_top_y| {
        with_controller(|ctrl| {
            ctrl.detail_thumb_model
                .update_visible_window(scroll_y, visible_h, grid_top_y);
        });
    });

    // ── View C: Reader ───────────────────────────────────────────────────────
    window.on_reader_viewport_resized(|w, h| {
        with_controller(|ctrl| ctrl.on_reader_viewport_resized(w, h));
    });
    window.on_reader_wheel_scrolled(|delta_y, ctrl_held, vp_w, vp_h| {
        with_controller(|ctrl| ctrl.on_reader_wheel(delta_y, ctrl_held, vp_w, vp_h));
    });
    window.on_reader_drag_delta(|dx, dy, vp_w, vp_h| {
        with_controller(|ctrl| ctrl.on_reader_drag(dx, dy, vp_w, vp_h));
    });
    window.on_reader_edge_clicked(|is_right| {
        with_controller(|ctrl| ctrl.on_reader_edge_click(is_right));
    });
    window.on_reader_key_arrow_left(|| {
        with_controller(|ctrl| ctrl.on_reader_edge_click(false));
    });
    window.on_reader_key_arrow_right(|| {
        with_controller(|ctrl| ctrl.on_reader_edge_click(true));
    });
    window.on_reader_key_next(|| {
        with_controller(|ctrl| ctrl.reader_key_flip(true));
    });
    window.on_reader_key_prev(|| {
        with_controller(|ctrl| ctrl.reader_key_flip(false));
    });
    window.on_reader_zoom_step(|delta| {
        with_controller(|ctrl| ctrl.reader_zoom_by(delta));
    });
    window.on_reader_zoom_reset(|| {
        with_controller(|ctrl| ctrl.reader_zoom_reset());
    });
    window.on_reader_set_view_mode(|mode| {
        with_controller(|ctrl| ctrl.reader_set_mode(mode_from_int(mode)));
    });
    window.on_reader_cycle_view_mode(|| {
        with_controller(|ctrl| ctrl.reader_cycle_mode());
    });
    window.on_reader_toggle_fullscreen(|| {
        with_controller(|ctrl| ctrl.reader_toggle_fullscreen());
    });
    window.on_reader_jump_page(|page| {
        with_controller(|ctrl| {
            ctrl.reader_jump_to(page.max(0) as usize, ScrollAnchor::Top);
        });
    });
    window.on_reader_strip_scrolled(|scroll_y, list_content_h| {
        with_controller(|ctrl| ctrl.on_reader_strip_scrolled(scroll_y, list_content_h));
    });
    window.on_reader_exit(|| {
        with_controller(|ctrl| ctrl.exit_reader());
    });

    // ── Settings Overlay ─────────────────────────────────────────────────────
    window.on_settings_opened(|| {
        with_controller(|ctrl| ctrl.sync_settings_to_ui());
    });
    window.on_settings_add_root(|| {
        with_controller(|ctrl| {
            if let Some(folder) = win_platform::pick_folder_dialog("選擇同人本書庫資料夾") {
                let s = folder.to_string_lossy().into_owned();
                if let Err(e) = ctrl.db.add_library_root(&s) {
                    ctrl.show_toast(&format!("新增書庫失敗：{e}"));
                } else {
                    ctrl.sync_settings_to_ui();
                    ctrl.show_toast("已新增書庫資料夾，點擊「立即掃描」開始匯入");
                }
            }
        });
    });
    window.on_settings_remove_root(|id| {
        with_controller(|ctrl| {
            let _ = ctrl.db.remove_library_root(id as i64);
            ctrl.sync_settings_to_ui();
        });
    });
    window.on_settings_request_zip_rename(|| {
        with_controller(|ctrl| {
            let count = ctrl.db.list_zip_books().map(|v| v.len()).unwrap_or(0);
            if count == 0 {
                ctrl.show_toast("書庫中沒有需要更名的 .zip 檔案");
                return;
            }
            if let Some(win) = ctrl.win.upgrade() {
                win.set_settings_zip_count(count as i32);
                win.set_settings_show_zip_confirm(true);
            }
        });
    });
    window.on_settings_confirm_zip_rename(|| {
        with_controller(|ctrl| match batch_rename_zip_to_cbz(&ctrl.db) {
            Ok(rep) => {
                ctrl.show_toast(&format!(
                    "已完成更名：成功 {} 個，略過衝突 {} 個",
                    rep.renamed, rep.skipped_conflicts
                ));
                ctrl.refresh_library();
            }
            Err(e) => ctrl.show_toast(&format!("批量更名失敗：{e}")),
        });
    });
    window.on_settings_open_data_dir(|| {
        with_controller(|ctrl| {
            if !win_platform::open_folder_in_explorer(&ctrl.data_dir) {
                ctrl.show_toast("無法開啟資料目錄");
            }
        });
    });
    window.on_settings_toggle_rebuild_thumbs(|| {
        with_controller(|ctrl| ctrl.toggle_rebuild_thumbnails());
    });
    window.on_settings_cleanup_orphan_thumbs(|| {
        with_controller(|ctrl| ctrl.cleanup_orphan_thumbs_now());
    });
    window.on_settings_browse_offline_db(|| {
        with_controller(|ctrl| {
            if let Some(file) = win_platform::pick_file_dialog(
                "選擇 E-Hentai 離線資料庫 (api_dump.sqlite)",
                "SQLite 資料庫",
                "*.sqlite;*.db",
            ) && let Some(win) = ctrl.win.upgrade()
            {
                win.set_settings_offline_db(file.to_string_lossy().into_owned().into());
            }
        });
    });
    window.on_settings_run_offline_match(|| {
        with_controller(|ctrl| ctrl.start_offline_batch_match());
    });
    window.on_settings_browse_eh_dict(|| {
        with_controller(|ctrl| {
            if let Some(file) = win_platform::pick_file_dialog(
                "選擇 EhTagTranslation 字典 (db.text.json)",
                "JSON 字典",
                "*.json",
            ) && let Some(win) = ctrl.win.upgrade()
            {
                win.set_settings_eh_dict(file.to_string_lossy().into_owned().into());
            }
        });
    });
    window.on_settings_apply_eh_dict(|| {
        with_controller(|ctrl| ctrl.apply_eh_translation_now());
    });
    window.on_settings_add_custom_source(|name, url_template, api_key| {
        with_controller(|ctrl| {
            match ctrl
                .db
                .add_custom_meta_source(&name, &url_template, &api_key)
            {
                Ok(_) => {
                    ctrl.sync_settings_to_ui();
                    if let Some(bid) = ctrl.detail_book_id {
                        ctrl.refresh_detail_source_count();
                        let _ = bid;
                    }
                    ctrl.show_toast(&format!("已新增第三方數據來源：{name}"));
                }
                Err(e) => ctrl.show_toast(&format!("新增來源失敗：{e}")),
            }
        });
    });
    window.on_settings_remove_custom_source(|id| {
        with_controller(|ctrl| {
            let _ = ctrl.db.delete_custom_meta_source(id as i64);
            ctrl.sync_settings_to_ui();
            ctrl.refresh_detail_source_count();
        });
    });
    window.on_settings_test_network(|| {
        with_controller(|ctrl| ctrl.test_network_from_settings());
    });
    window.on_settings_save(|| {
        with_controller(|ctrl| ctrl.save_settings_from_ui());
    });
}

impl AppController {
    fn show_toast(&self, msg: &str) {
        if let Some(win) = self.win.upgrade() {
            win.set_toast_message(msg.into());
            let win_weak = self.win.clone();
            self.toast_timer.start(
                slint::TimerMode::SingleShot,
                std::time::Duration::from_secs(6),
                move || {
                    if let Some(w) = win_weak.upgrade() {
                        w.set_toast_message(slint::SharedString::new());
                    }
                },
            );
        }
    }

    fn online_cfg(&self) -> OnlineFetchConfig {
        OnlineFetchConfig::from_settings_with_interval(
            &self.settings.nhentai_api_key,
            self.settings.proxy_mode,
            &self.settings.proxy_url,
            self.settings.batch_interval_preset,
        )
    }

    fn window_scale_factor(&self) -> f32 {
        self.win
            .upgrade()
            .map(|w| w.window().scale_factor())
            .unwrap_or(1.0)
    }

    fn apply_grid_layout(&mut self, grid_width: i32) {
        let usable = (grid_width - 28).max(600);
        self.last_grid_width = grid_width.max(640);
        let divisor = self.settings.card_density.target_card_width();
        let (min_cols, max_cols) = match self.settings.card_density {
            CardDensity::Compact => (5, 7),
            CardDensity::Standard => (4, 7),
            CardDensity::Spacious => (3, 6),
        };
        let cols = (usable / divisor).clamp(min_cols, max_cols) as usize;
        let spacing_total = (cols.saturating_sub(1) as i32) * 14;
        let card_logical_w = ((usable - spacing_total) / (cols as i32)).max(140) as u32;
        let dpi = self.window_scale_factor();
        let decode_w = compute_grid_thumb_decode_width(card_logical_w, dpi);

        self.grid_model.set_columns(cols);
        self.grid_model.set_decode_width(decode_w);
        if let Some(win) = self.win.upgrade() {
            win.set_grid_columns(cols as i32);
        }
    }

    // ── Library & Taxonomy Methods ───────────────────────────────────────────

    fn refresh_sidebar(&self) {
        let Some(win) = self.win.upgrade() else {
            return;
        };
        if let Ok(stats) = self.db.get_stats() {
            win.set_total_books(stats.total_books as i32);
            win.set_recent_books(stats.recent_books as i32);
            win.set_unmatched_books(stats.unmatched_books as i32);
            win.set_pending_unmatched_books(stats.pending_unmatched_books as i32);
            win.set_not_found_books(stats.not_found_books as i32);
        }
        if let Ok(cols) = self.db.list_collections() {
            let ui_cols: Vec<CollectionItem> = cols
                .into_iter()
                .map(|c| CollectionItem {
                    id: c.id as i32,
                    name: c.name.into(),
                    count: c.book_count as i32,
                    contains_book: false,
                })
                .collect();
            win.set_collections(ModelRc::new(VecModel::from(ui_cols)));
        }

        // Cleanly separated namespace lists in sidebar (no longer mixed together!)
        if let Ok(langs) = self.db.list_popular_tags(Some(TagNamespace::Language), 5) {
            let chips: Vec<TagChipData> = langs
                .iter()
                .filter(|t| t.name != "translated")
                .map(tag_to_chip)
                .collect();
            win.set_popular_languages(ModelRc::new(VecModel::from(chips)));
        }
        if let Ok(parodies) = self.db.list_popular_tags(Some(TagNamespace::Parody), 6) {
            let chips: Vec<TagChipData> = parodies.iter().map(tag_to_chip).collect();
            win.set_popular_parodies(ModelRc::new(VecModel::from(chips)));
        }
        if let Ok(artists) = self.db.list_popular_tags(Some(TagNamespace::Artist), 6) {
            let chips: Vec<TagChipData> = artists.iter().map(tag_to_chip).collect();
            win.set_popular_artists(ModelRc::new(VecModel::from(chips)));
        }
    }

    fn refresh_library(&self) {
        let query = SearchQuery::parse(&self.search_text, self.scope, self.sort);
        match self.db.query_books(&query, 50_000, 0) {
            Ok((books, total)) => {
                self.grid_model.set_books(books);
                if let Some(win) = self.win.upgrade() {
                    win.set_filtered_count(total as i32);
                }
            }
            Err(e) => self.show_toast(&format!("查詢失敗：{e}")),
        }
    }

    fn open_taxonomy(&mut self, category: TaxonomyCategory) {
        self.taxonomy_category = category;
        self.taxonomy_filter.clear();
        if let Some(win) = self.win.upgrade() {
            win.set_taxonomy_filter(slint::SharedString::new());
            win.set_active_view(3);
            win.invoke_focus_main_keys();
        }
        self.refresh_taxonomy_view();
    }

    fn refresh_taxonomy_view(&self) {
        let Some(win) = self.win.upgrade() else {
            return;
        };
        win.set_taxonomy_category(self.taxonomy_category.to_index());
        win.set_taxonomy_sort(match self.taxonomy_sort {
            TaxonomySort::Popular => 0,
            TaxonomySort::Alpha => 1,
        });
        match self.db.list_taxonomy_tags(
            self.taxonomy_category,
            &self.taxonomy_filter,
            self.taxonomy_sort,
            800,
        ) {
            Ok(tags) => {
                win.set_taxonomy_total(tags.len() as i32);
                let rows = build_taxonomy_rows(&tags);
                win.set_taxonomy_rows(ModelRc::new(VecModel::from(rows)));
            }
            Err(e) => self.show_toast(&format!("讀取標籤分類失敗：{e}")),
        }
    }

    fn on_search_edited(&mut self, text: &str) {
        self.search_text = text.to_string();
        let last_tok = text.split_whitespace().last().unwrap_or("");
        let clean = last_tok.trim_start_matches('-');
        let Some(win) = self.win.upgrade() else {
            return;
        };

        if clean.is_empty() {
            win.set_autocomplete_items(ModelRc::new(VecModel::<AutocompleteItem>::default()));
            self.search_debounce_timer.stop();
            self.refresh_library();
            return;
        }

        // Smooth 180ms live filtering while typing
        self.search_debounce_timer.start(
            slint::TimerMode::SingleShot,
            std::time::Duration::from_millis(180),
            || {
                with_controller(|ctrl| ctrl.refresh_library());
            },
        );

        if let Ok(tags) = self.db.autocomplete_tags(clean, 8) {
            let items: Vec<AutocompleteItem> = tags
                .into_iter()
                .map(|t| {
                    let display = if t.name_zh.is_empty() {
                        t.name.clone()
                    } else {
                        format!("{} ({})", t.name_zh, t.name)
                    };
                    let token = format_tag_token(t.namespace.as_str(), &t.name);
                    AutocompleteItem {
                        namespace: t.namespace.as_str().into(),
                        name: t.name.into(),
                        display_label: display.into(),
                        query_token: token.into(),
                        count: t.book_count as i32,
                    }
                })
                .collect();
            win.set_autocomplete_items(ModelRc::new(VecModel::from(items)));
        }
    }

    fn apply_autocomplete_token(&mut self, token: &str) {
        let mut parts: Vec<String> = self
            .search_text
            .split_whitespace()
            .map(ToString::to_string)
            .collect();
        if let Some(last) = parts.last_mut() {
            let prefix = if last.starts_with('-') { "-" } else { "" };
            *last = format!("{prefix}{token}");
        } else {
            parts.push(token.to_string());
        }
        self.search_text = format!("{} ", parts.join(" "));
        if let Some(win) = self.win.upgrade() {
            win.set_search_text(self.search_text.clone().into());
            win.set_autocomplete_items(ModelRc::new(VecModel::<AutocompleteItem>::default()));
        }
        self.refresh_library();
    }

    fn set_sort_order(&mut self, idx: i32) {
        self.sort = match idx {
            1 => SortOrder::TitleAsc,
            2 => SortOrder::PageCountDesc,
            3 => SortOrder::RatingDesc,
            4 => SortOrder::LastReadDesc,
            _ => SortOrder::ImportedDesc,
        };
        if let Some(win) = self.win.upgrade() {
            win.set_sort_order(idx.clamp(0, 4));
        }
        self.refresh_library();
    }

    fn reset_to_home(&mut self) {
        self.search_debounce_timer.stop();
        self.search_text.clear();
        self.scope = LibraryScope::All;
        if let Some(win) = self.win.upgrade() {
            win.set_search_text(slint::SharedString::new());
            win.set_autocomplete_items(ModelRc::new(VecModel::<AutocompleteItem>::default()));
            win.set_active_scope(0);
            win.set_active_collection_id(-1);
        }
        self.refresh_library();
    }

    fn set_scope(&mut self, scope_kind: i32, col_id: i64) {
        self.scope = match scope_kind {
            1 => LibraryScope::RecentRead,
            2 => LibraryScope::UnmatchedMeta,
            3 => LibraryScope::Collection(col_id),
            4 => LibraryScope::NotFoundOnNhentai,
            _ => LibraryScope::All,
        };
        if let Some(win) = self.win.upgrade() {
            win.set_active_scope(scope_kind);
            win.set_active_collection_id(col_id as i32);
        }
        self.refresh_library();
    }

    fn toggle_favorite(&mut self, book_id: i64) {
        match self.db.toggle_default_favorite(book_id) {
            Ok(is_fav) => {
                self.grid_model.update_favorite(book_id, is_fav);
                self.refresh_sidebar();
            }
            Err(e) => self.show_toast(&format!("收藏操作失敗：{e}")),
        }
    }

    fn apply_tag_filter(&mut self, ns: &str, name: &str, mode: i32) {
        let token = format_tag_token(ns, name);
        match mode {
            1 => {
                if self.search_text.trim().is_empty() {
                    self.search_text = token;
                } else {
                    self.search_text = format!("{} {token}", self.search_text.trim());
                }
            }
            2 => {
                if self.search_text.trim().is_empty() {
                    self.search_text = format!("-{token}");
                } else {
                    self.search_text = format!("{} -{token}", self.search_text.trim());
                }
            }
            _ => {
                self.search_text = token;
            }
        }

        self.scope = LibraryScope::All;
        self.close_detail_to_library();
        if let Some(win) = self.win.upgrade() {
            win.set_active_scope(0);
            win.set_search_text(self.search_text.clone().into());
        }
        self.refresh_library();
    }

    fn start_background_scan(&mut self) {
        if self.is_scanning {
            return;
        }
        let roots: Vec<PathBuf> = match self.db.list_library_roots() {
            Ok(list) if !list.is_empty() => list.into_iter().map(|r| PathBuf::from(r.path)).collect(),
            _ => {
                self.show_toast("請先在「設定」中新增至少一個書庫資料夾");
                return;
            }
        };

        self.is_scanning = true;
        if let Some(win) = self.win.upgrade() {
            win.set_is_scanning(true);
            win.set_scan_status_text("正在掃描書庫...".into());
        }

        let db_path = self.db_path.clone();
        let thumbs_dir = self.thumbs_dir.clone();
        let dict = self.translation_dict.clone();
        let thumb_preset = self.settings.thumb_quality;

        let spawn_res = std::thread::Builder::new()
            .name("dv-scanner".to_string())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    let (prog_tx, prog_rx) = crossbeam_channel::bounded::<ScanProgress>(32);
                    let _prog_relay = std::thread::spawn(move || {
                        for p in prog_rx {
                            let status = format!(
                                "掃描中 {}/{}（新增 {} / 略過 {}）",
                                p.processed,
                                p.total_discovered,
                                p.added_or_updated,
                                p.skipped_unchanged
                            );
                            let _ = slint::invoke_from_event_loop(move || {
                                with_controller(|ctrl| {
                                    if let Some(win) = ctrl.win.upgrade() {
                                        win.set_scan_status_text(status.into());
                                    }
                                });
                            });
                        }
                    });

                    let result = Database::open(&db_path)
                        .map_err(doujinvault_core::error::CoreError::from)
                        .and_then(|mut bg_db| {
                            scan_library_roots_with_quality(
                                &mut bg_db,
                                &roots,
                                &thumbs_dir,
                                thumb_preset,
                                dict.as_deref(),
                                Some(&prog_tx),
                                None,
                            )
                        });
                    drop(prog_tx);
                    result
                }));

                let _ = slint::invoke_from_event_loop(move || {
                    with_controller(|ctrl| {
                        ctrl.is_scanning = false;
                        if let Some(win) = ctrl.win.upgrade() {
                            win.set_is_scanning(false);
                            win.set_scan_status_text(slint::SharedString::new());
                        }
                        match outcome {
                            Ok(Ok(rep)) => {
                                let warn_note = if rep.warnings.is_empty() {
                                    String::new()
                                } else {
                                    format!("，略過 {} 項警告", rep.warnings.len())
                                };
                                let msg = format!(
                                    "掃描完成：新增/更新 {} 本、未變更 {} 本、移除 {} 本{warn_note}",
                                    rep.added_or_updated, rep.skipped_unchanged, rep.removed_missing
                                );
                                let kind = if rep.warnings.is_empty() { 1 } else { 2 };
                                ctrl.set_persistent_task_result(&msg, kind);
                                ctrl.show_toast(&msg);
                                ctrl.refresh_sidebar();
                                ctrl.refresh_library();
                            }
                            Ok(Err(e)) => {
                                let msg = format!("掃描失敗：{e}");
                                ctrl.set_persistent_task_result(&msg, 2);
                                ctrl.show_toast(&msg);
                            }
                            Err(payload) => {
                                let msg = format!(
                                    "掃描發生非預期異常（已寫入 crash.log）：{}",
                                    format_panic_payload(payload.as_ref())
                                );
                                ctrl.set_persistent_task_result(&msg, 2);
                                ctrl.show_toast(&msg);
                            }
                        }
                    });
                });
            });

        if let Err(e) = spawn_res {
            self.is_scanning = false;
            if let Some(win) = self.win.upgrade() {
                win.set_is_scanning(false);
                win.set_scan_status_text(slint::SharedString::new());
            }
            self.show_toast(&format!("無法啟動掃描執行緒：{e}"));
        }
    }

    /// One-click background smart batch matcher: tries nhentai API v2 first, gracefully degrades
    /// to E-Hentai (cover SHA-1 + title) on 401/403/429, and logs details to `batch_match.log`.
    fn toggle_batch_smart_match(&mut self) {
        if let Some(cancel) = &self.batch_cancel {
            if !cancel.swap(true, Ordering::AcqRel) {
                self.show_toast("正在停止智能批量補全，請稍候...");
                if let Some(win) = self.win.upgrade() {
                    win.set_batch_match_text("正在停止智能補全...".into());
                }
            }
            return;
        }

        let unmatched = match self.db.list_unmatched_books() {
            Ok(list) if !list.is_empty() => list,
            Ok(_) => {
                self.show_toast("目前沒有待補全的未匹配同人本（已查無結果者已自動略過）");
                return;
            }
            Err(e) => {
                self.show_toast(&format!("讀取未匹配書單失敗：{e}"));
                return;
            }
        };

        self.start_batch_match_job(BatchMode::SmartMultiSource, unmatched);
    }

    /// One-click enhanced smart batch retry (nhentai v2 + artist aliases + pages range + E-Hentai)
    /// for books previously marked `nh_not_found = 1`.
    fn start_smart_retry_for_not_found(&mut self) {
        if self.batch_cancel.is_some() {
            self.show_toast("已有批量補全任務正在執行中");
            return;
        }
        let targets = match self.db.list_nh_not_found_books() {
            Ok(list) if !list.is_empty() => list,
            Ok(_) => {
                self.show_toast("目前沒有待處理的「查無結果」本子");
                return;
            }
            Err(e) => {
                self.show_toast(&format!("讀取查無結果書單失敗：{e}"));
                return;
            }
        };

        self.start_batch_match_job(BatchMode::SmartMultiSource, targets);
    }

    /// One-click E-Hentai fallback batch matcher for books previously marked `nh_not_found = 1`.
    fn start_ehentai_batch_for_not_found(&mut self) {
        if self.batch_cancel.is_some() {
            self.show_toast("已有批量補全任務正在執行中");
            return;
        }
        let targets = match self.db.list_nh_not_found_books() {
            Ok(list) if !list.is_empty() => list,
            Ok(_) => {
                self.show_toast("目前沒有待處理的「查無結果」本子");
                return;
            }
            Err(e) => {
                self.show_toast(&format!("讀取查無結果書單失敗：{e}"));
                return;
            }
        };

        self.start_batch_match_job(BatchMode::EHentaiOnly, targets);
    }

    fn start_batch_match_job(&mut self, mode: BatchMode, targets: Vec<UnmatchedBookRow>) {
        let cancel = Arc::new(AtomicBool::new(false));
        self.batch_cancel = Some(Arc::clone(&cancel));
        let cfg = self.online_cfg();
        let db_path = self.db_path.clone();
        let log_path = self
            .db_path
            .parent()
            .map(|p| p.join("batch_match.log"))
            .unwrap_or_else(|| PathBuf::from("batch_match.log"));
        let dict = self.translation_dict.clone();
        let run_opts = BatchRunOptions {
            auto_fallback_ehentai: self.settings.auto_fallback_ehentai,
        };
        let total = targets.len();
        let thread_name = match mode {
            BatchMode::SmartMultiSource => "dv-batch-matcher",
            BatchMode::EHentaiOnly => "dv-eh-batch-matcher",
        };
        let startup_label = match mode {
            BatchMode::SmartMultiSource => format!("智能補全啟動中 (0/{total})..."),
            BatchMode::EHentaiOnly => format!("E-Hentai 補全啟動中 (0/{total})..."),
        };

        if let Some(win) = self.win.upgrade() {
            win.set_is_batch_matching(true);
            win.set_batch_status_kind(0);
            win.set_batch_match_text(startup_label.into());
            win.set_has_batch_log(log_path.is_file());
        }

        let spawn_res = std::thread::Builder::new()
            .name(thread_name.to_string())
            .spawn(move || {
                let run_result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    match Database::open(&db_path) {
                        Ok(mut bg_db) => {
                            let aliases = bg_db.learn_artist_aliases().unwrap_or_default();
                            let provider = LiveMetadataProvider::with_aliases(&cfg, aliases);
                            Ok(run_online_batch_match_with_options(
                                &mut bg_db,
                                &targets,
                                mode,
                                run_opts,
                                &provider,
                                dict.as_deref(),
                                Some(cancel.as_ref()),
                                Some(&log_path),
                                |prog| {
                                    let text = prog.format_status_line(mode);
                                    let _ = slint::invoke_from_event_loop(move || {
                                        with_controller(|ctrl| {
                                            if let Some(win) = ctrl.win.upgrade() {
                                                win.set_batch_match_text(text.into());
                                                win.set_has_batch_log(
                                                    ctrl.batch_log_path().is_file(),
                                                );
                                            }
                                        });
                                    });
                                },
                            ))
                        }
                        Err(e) => Err(format!("背景執行緒無法開啟資料庫：{e}")),
                    }
                }));

                let _ = slint::invoke_from_event_loop(move || {
                    with_controller(|ctrl| {
                        ctrl.batch_cancel = None;
                        if let Some(win) = ctrl.win.upgrade() {
                            win.set_is_batch_matching(false);
                        }
                        ctrl.refresh_sidebar();
                        ctrl.refresh_library();
                        match run_result {
                            Ok(Ok(summary)) => {
                                let summary_line = summary.format_summary_line(mode);
                                let kind = if summary.has_warning_or_error() { 2 } else { 1 };
                                ctrl.set_persistent_task_result(&summary_line, kind);
                                ctrl.show_toast(&summary_line);
                            }
                            Ok(Err(err)) => {
                                ctrl.set_persistent_task_result(&err, 2);
                                ctrl.show_toast(&err);
                            }
                            Err(payload) => {
                                let msg = format!(
                                    "批量補全發生非預期異常（已寫入 crash.log）：{}",
                                    format_panic_payload(payload.as_ref())
                                );
                                ctrl.set_persistent_task_result(&msg, 2);
                                ctrl.show_toast(&msg);
                            }
                        }
                    });
                });
            });

        if let Err(e) = spawn_res {
            self.batch_cancel = None;
            if let Some(win) = self.win.upgrade() {
                win.set_is_batch_matching(false);
            }
            let msg = format!("無法啟動批量補全執行緒：{e}");
            self.set_persistent_task_result(&msg, 2);
            self.show_toast(&msg);
        }
    }

    fn batch_log_path(&self) -> PathBuf {
        self.db_path
            .parent()
            .map(|p| p.join("batch_match.log"))
            .unwrap_or_else(|| PathBuf::from("batch_match.log"))
    }

    fn restore_last_batch_status(&self) {
        let Some(win) = self.win.upgrade() else {
            return;
        };
        let log_path = self.batch_log_path();
        win.set_has_batch_log(log_path.is_file());

        match self.db.load_kv_setting(LAST_BATCH_SUMMARY_KEY) {
            Ok(Some(saved)) => {
                if !saved.trim().is_empty() {
                    let kind = self
                        .db
                        .load_kv_setting(LAST_BATCH_KIND_KEY)
                        .ok()
                        .flatten()
                        .and_then(|v| v.parse::<i32>().ok())
                        .unwrap_or(1);
                    win.set_batch_status_kind(kind);
                    win.set_batch_match_text(saved.into());
                }
            }
            Ok(None) => {
                // First launch after upgrade: surface the most recent completed run from batch_match.log
                if let Some(last_line) = read_last_summary_from_log(&log_path) {
                    win.set_batch_status_kind(1);
                    win.set_batch_match_text(last_line.into());
                }
            }
            Err(_) => {}
        }
    }

    fn set_persistent_task_result(&self, text: &str, status_kind: i32) {
        let _ = self.db.save_kv_setting(LAST_BATCH_SUMMARY_KEY, text);
        let _ = self
            .db
            .save_kv_setting(LAST_BATCH_KIND_KEY, &status_kind.to_string());
        if let Some(win) = self.win.upgrade() {
            win.set_batch_status_kind(status_kind);
            win.set_batch_match_text(text.into());
            win.set_has_batch_log(self.batch_log_path().is_file());
        }
    }

    fn dismiss_batch_status(&self) {
        let _ = self.db.save_kv_setting(LAST_BATCH_SUMMARY_KEY, "");
        if let Some(win) = self.win.upgrade() {
            win.set_batch_match_text(slint::SharedString::new());
            win.set_batch_status_kind(0);
        }
    }

    fn open_batch_log(&self) {
        let path = self.batch_log_path();
        if !win_platform::open_local_file(&path) {
            self.show_toast("目前尚無可開啟的批量補全日誌 (batch_match.log)");
        }
    }

    fn copy_batch_status(&self) {
        if let Some(win) = self.win.upgrade() {
            let text = win.get_batch_match_text().to_string();
            self.copy_text_with_toast(&text, "執行結果");
        }
    }

    fn copy_text_with_toast(&self, text: &str, label: &str) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        if win_platform::copy_text_to_clipboard(trimmed) {
            self.show_toast(&format!("已複製{label}：{trimmed}"));
        } else {
            self.show_toast("寫入系統剪貼簿失敗");
        }
    }

    fn copy_detail_tag_group(&self, group_label: &str) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        let Ok(detail) = self.db.get_book_detail(book_id) else {
            return;
        };
        let namespaces: &[TagNamespace] = if group_label.contains("原作") {
            &[TagNamespace::Parody]
        } else if group_label.contains("角色") {
            &[TagNamespace::Character]
        } else if group_label.contains("標籤") {
            &[TagNamespace::Female, TagNamespace::Male, TagNamespace::Mixed]
        } else if group_label.contains("作者") {
            &[TagNamespace::Artist]
        } else if group_label.contains("社團") {
            &[TagNamespace::Group]
        } else if group_label.contains("語言") {
            &[TagNamespace::Language]
        } else if group_label.contains("分類") {
            &[TagNamespace::Category]
        } else {
            &[TagNamespace::Other]
        };
        let names: Vec<&str> = detail
            .tags
            .iter()
            .filter(|t| namespaces.contains(&t.namespace))
            .map(|t| t.name.as_str())
            .collect();
        if names.is_empty() {
            return;
        }
        let joined = names.join(", ");
        if win_platform::copy_text_to_clipboard(&joined) {
            self.show_toast(&format!("已複製 {group_label}（{} 項）：{joined}", names.len()));
        }
    }

    fn copy_detail_all_info(&self) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        let Ok(detail) = self.db.get_book_detail(book_id) else {
            return;
        };
        let mut lines = Vec::new();
        lines.push(format!("標題: {}", detail.title));
        if !detail.title_jp.is_empty() {
            lines.push(format!("原標題: {}", detail.title_jp));
        }
        let artists: Vec<&str> = detail
            .tags
            .iter()
            .filter(|t| t.namespace == TagNamespace::Artist)
            .map(|t| t.name.as_str())
            .collect();
        if !artists.is_empty() {
            lines.push(format!("作者: {}", artists.join(", ")));
        }
        let groups: Vec<&str> = detail
            .tags
            .iter()
            .filter(|t| t.namespace == TagNamespace::Group)
            .map(|t| t.name.as_str())
            .collect();
        if !groups.is_empty() {
            lines.push(format!("社團: {}", groups.join(", ")));
        }
        let parodies: Vec<&str> = detail
            .tags
            .iter()
            .filter(|t| t.namespace == TagNamespace::Parody)
            .map(|t| t.name.as_str())
            .collect();
        if !parodies.is_empty() {
            lines.push(format!("原作: {}", parodies.join(", ")));
        }
        let all_tags: Vec<String> = detail
            .tags
            .iter()
            .map(|t| format!("{}:{}", t.namespace, t.name))
            .collect();
        if !all_tags.is_empty() {
            lines.push(format!("標籤: {}", all_tags.join(", ")));
        }
        lines.push(format!("頁數: {}", detail.page_count));
        if !detail.raw_filename.is_empty() {
            lines.push(format!("原始檔名: {}", detail.raw_filename));
        }
        if !detail.file_path.is_empty() {
            lines.push(format!("檔案路徑: {}", detail.file_path));
        }
        if !detail.cover_sha1.is_empty() {
            lines.push(format!("封面 SHA-1: {}", detail.cover_sha1));
        }
        if !detail.source_url.is_empty() {
            lines.push(format!("來源網址: {}", detail.source_url));
        }
        let full = lines.join("\r\n");
        if win_platform::copy_text_to_clipboard(&full) {
            self.show_toast("已複製同人本完整資訊至剪貼簿");
        }
    }

    // ── View B: Detail Methods ───────────────────────────────────────────────

    fn open_book_detail(&mut self, book_id: i64) {
        let Ok(detail) = self.db.get_book_detail(book_id) else {
            self.show_toast("找不到該本子的詳細資料");
            return;
        };

        self.detail_book_id = Some(book_id);
        self.detail_file_path = Some(PathBuf::from(&detail.file_path));
        let (primary_title, secondary_title) = if self.settings.title_display_mode
            == TitleDisplayMode::PreferJapanese
            && !detail.title_jp.trim().is_empty()
        {
            (detail.title_jp.clone(), detail.title.clone())
        } else {
            (detail.title.clone(), detail.title_jp.clone())
        };
        self.detail_title = primary_title.clone();
        self.detail_source_url = detail.source_url.clone();
        let (prev_id, next_id) = self.grid_model.adjacent_book_ids(book_id);
        self.detail_prev_book_id = prev_id;
        self.detail_next_book_id = next_id;
        self.detail_gen = self.detail_gen.wrapping_add(1);
        let cur_gen = self.detail_gen;

        let dpi = self.window_scale_factor();
        let page_thumb_w = compute_detail_page_thumb_width(
            ((self.last_grid_width.max(960) - 40) / 6).max(140) as u32,
            dpi,
        );
        let _ = self.detail_thumb_tx.send(DetailThumbRequest::OpenBook {
            book_gen: cur_gen,
            path: PathBuf::from(&detail.file_path),
        });
        self.detail_thumb_model.set_decode_width(page_thumb_w);
        self.detail_thumb_model
            .reset(detail.page_count as usize, cur_gen);

        let target_cover_w = compute_detail_cover_width(248, dpi);
        let (cover_img, needs_hidpi_cover) =
            self.load_cover_image(book_id, &detail.thumb_rel_path, target_cover_w);
        if needs_hidpi_cover {
            let _ = self.detail_thumb_tx.send(DetailThumbRequest::DecodeCover {
                book_gen: cur_gen,
                target_width: target_cover_w,
            });
        }
        let tag_groups = build_grouped_tags(&detail.tags);
        let has_content_tags = detail.tags.iter().any(|t| {
            matches!(
                t.namespace,
                TagNamespace::Female | TagNamespace::Male | TagNamespace::Mixed
            )
        });
        let gallery_id_badge = extract_nhentai_id(&detail.source_url)
            .map(|id| format!("#{id}"))
            .unwrap_or_default();
        let custom_source_count = self
            .db
            .list_custom_meta_sources()
            .map(|v| v.len())
            .unwrap_or(0);

        let collections: Vec<CollectionItem> = self
            .db
            .list_collections()
            .unwrap_or_default()
            .into_iter()
            .map(|c| CollectionItem {
                id: c.id as i32,
                name: c.name.into(),
                count: c.book_count as i32,
                contains_book: detail.collection_ids.contains(&c.id),
            })
            .collect();
        let collection_rows = build_collection_rows(collections);

        let artists_copy_text: String = detail
            .tags
            .iter()
            .filter(|t| matches!(t.namespace, TagNamespace::Artist | TagNamespace::Group))
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>()
            .join(" / ");

        if let Some(win) = self.win.upgrade() {
            win.set_detail_book_id(book_id as i32);
            win.set_detail_title(primary_title.into());
            win.set_detail_title_jp(secondary_title.into());
            win.set_detail_gallery_id(gallery_id_badge.into());
            win.set_detail_source_url(detail.source_url.into());
            win.set_detail_raw_filename(detail.raw_filename.into());
            win.set_detail_file_path(detail.file_path.into());
            win.set_detail_cover_sha1(detail.cover_sha1.into());
            win.set_detail_artists_copy_text(artists_copy_text.into());
            win.set_detail_format_badge(detail.file_format.display_badge().into());
            win.set_detail_file_size(format_bytes(detail.file_size).into());
            win.set_detail_imported_date(format_unix_date(detail.imported_at).into());
            win.set_detail_page_count(detail.page_count as i32);
            win.set_detail_last_read_page(detail.last_read_page as i32);
            win.set_detail_rating(detail.rating as i32);
            win.set_detail_nh_not_found(detail.nh_not_found);
            win.set_detail_has_content_tags(has_content_tags);
            win.set_detail_custom_source_count(custom_source_count as i32);
            win.set_detail_has_prev_book(prev_id.is_some());
            win.set_detail_has_next_book(next_id.is_some());
            win.set_detail_cover(cover_img);
            win.set_detail_tag_groups(ModelRc::new(VecModel::from(tag_groups)));
            win.set_detail_collection_rows(ModelRc::new(VecModel::from(collection_rows)));
            win.set_detail_url_input(slint::SharedString::new());
            win.set_detail_show_candidates(false);
            win.set_detail_show_manual_editor(false);
            win.set_active_view(1);
            win.invoke_focus_main_keys();
        }
    }

    fn refresh_detail_source_count(&self) {
        if let Some(win) = self.win.upgrade() {
            let count = self
                .db
                .list_custom_meta_sources()
                .map(|v| v.len())
                .unwrap_or(0);
            win.set_detail_custom_source_count(count as i32);
        }
    }

    fn close_detail_to_library(&mut self) {
        self.detail_thumb_model.clear();
        let _ = self.detail_thumb_tx.send(DetailThumbRequest::CloseBook);
        if let Some(win) = self.win.upgrade() {
            win.set_detail_cover(Image::default());
            win.set_active_view(0);
        }
    }

    fn set_detail_rating(&mut self, rating: u8) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        if self.db.set_book_rating(book_id, rating).is_ok() {
            if let Some(win) = self.win.upgrade() {
                win.set_detail_rating(rating as i32);
            }
            // Update card in-place without resetting library scroll position
            self.grid_model.update_rating(book_id, rating);
        }
    }

    fn toggle_detail_collection(&mut self, col_id: i64) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        let Ok(detail) = self.db.get_book_detail(book_id) else {
            return;
        };
        if detail.collection_ids.contains(&col_id) {
            let _ = self.db.remove_book_from_collection(col_id, book_id);
        } else {
            let _ = self.db.add_book_to_collection(col_id, book_id);
        }
        self.open_book_detail(book_id);
        self.refresh_sidebar();
    }

    fn start_online_import(&mut self, url_or_code: &str) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        if self.win.upgrade().is_some_and(|w| w.get_detail_is_fetching()) {
            return;
        }
        let input = url_or_code.trim().to_string();
        if input.is_empty() {
            return;
        }
        let cfg = self.online_cfg();

        if let Some(win) = self.win.upgrade() {
            win.set_detail_is_fetching(true);
        }

        let spawn_res = std::thread::Builder::new()
            .name("dv-online-import".to_string())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    fetch_by_reference(&input, &cfg)
                }));
                let _ = slint::invoke_from_event_loop(move || {
                    with_controller(|ctrl| {
                        if let Some(win) = ctrl.win.upgrade() {
                            win.set_detail_is_fetching(false);
                        }
                        match outcome {
                            Ok(Ok(meta)) => {
                                ctrl.persist_fetched_metadata(book_id, meta);
                                ctrl.show_toast("已成功導入線上元數據");
                            }
                            Ok(Err(e)) => ctrl.show_toast(&format!("線上導入失敗：{e}")),
                            Err(payload) => ctrl.show_toast(&format!(
                                "線上導入發生非預期異常（已寫入 crash.log）：{}",
                                format_panic_payload(payload.as_ref())
                            )),
                        }
                    });
                });
            });

        if let Err(e) = spawn_res {
            if let Some(win) = self.win.upgrade() {
                win.set_detail_is_fetching(false);
            }
            self.show_toast(&format!("無法啟動線上導入執行緒：{e}"));
        }
    }

    fn start_nhentai_smart_search(&mut self) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        if self.win.upgrade().is_some_and(|w| w.get_detail_is_fetching()) {
            return;
        }
        let Ok(detail) = self.db.get_book_detail(book_id) else {
            return;
        };
        let (title, artists, lang_badge) = resolve_detail_search_inputs(&detail);
        let pages = detail.page_count;
        let cfg = self.online_cfg();
        let aliases = self.db.learn_artist_aliases().ok();

        if let Some(win) = self.win.upgrade() {
            win.set_detail_is_fetching(true);
        }

        let spawn_res = std::thread::Builder::new()
            .name("dv-nh-search".to_string())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    smart_search_nhentai_with_aliases(
                        &title,
                        &artists,
                        pages,
                        &lang_badge,
                        aliases.as_ref(),
                        &cfg,
                        None,
                        3,
                    )
                }));
                let _ = slint::invoke_from_event_loop(move || {
                    with_controller(|ctrl| {
                        if let Some(win) = ctrl.win.upgrade() {
                            win.set_detail_is_fetching(false);
                        }
                        match outcome {
                            Ok(Ok(list)) if !list.is_empty() => ctrl.present_candidates(list),
                            Ok(Ok(_)) => {
                                let _ = ctrl.db.mark_book_nh_not_found(book_id, true);
                                ctrl.open_book_detail(book_id);
                                ctrl.refresh_sidebar();
                                ctrl.show_toast(
                                    "nhentai 查無此同人本元數據，請使用上方提示改由 E-Hentai 或第三方來源搜尋",
                                );
                            }
                            Ok(Err(e)) => ctrl.show_toast(&format!("nhentai 查詢失敗：{e}")),
                            Err(payload) => ctrl.show_toast(&format!(
                                "nhentai 查詢發生非預期異常（已寫入 crash.log）：{}",
                                format_panic_payload(payload.as_ref())
                            )),
                        }
                    });
                });
            });

        if let Err(e) = spawn_res {
            if let Some(win) = self.win.upgrade() {
                win.set_detail_is_fetching(false);
            }
            self.show_toast(&format!("無法啟動查詢執行緒：{e}"));
        }
    }

    fn start_ehentai_search(&mut self) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        if self.win.upgrade().is_some_and(|w| w.get_detail_is_fetching()) {
            return;
        }
        let Ok(detail) = self.db.get_book_detail(book_id) else {
            return;
        };
        let (title, artists, lang_badge) = resolve_detail_search_inputs(&detail);
        let sha1 = detail.cover_sha1.clone();
        let pages = detail.page_count;
        let cfg = self.online_cfg();

        if let Some(win) = self.win.upgrade() {
            win.set_detail_is_fetching(true);
        }
        self.show_toast("正在透過 E-Hentai（封面雜湊＋標題）查詢...");

        let spawn_res = std::thread::Builder::new()
            .name("dv-eh-search".to_string())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    search_ehentai_candidates_with_options(
                        &title,
                        &sha1,
                        pages,
                        &artists,
                        &lang_badge,
                        &cfg,
                        None,
                    )
                }));
                let _ = slint::invoke_from_event_loop(move || {
                    with_controller(|ctrl| {
                        if let Some(win) = ctrl.win.upgrade() {
                            win.set_detail_is_fetching(false);
                        }
                        match outcome {
                            Ok(Ok(list)) if !list.is_empty() => ctrl.present_candidates(list),
                            Ok(Ok(_)) => {
                                ctrl.show_toast("E-Hentai 亦查無結果，可於設定新增其他第三方來源")
                            }
                            Ok(Err(e)) => ctrl.show_toast(&format!("E-Hentai 搜尋失敗：{e}")),
                            Err(payload) => ctrl.show_toast(&format!(
                                "E-Hentai 搜尋發生非預期異常（已寫入 crash.log）：{}",
                                format_panic_payload(payload.as_ref())
                            )),
                        }
                    });
                });
            });

        if let Err(e) = spawn_res {
            if let Some(win) = self.win.upgrade() {
                win.set_detail_is_fetching(false);
            }
            self.show_toast(&format!("無法啟動 E-Hentai 搜尋執行緒：{e}"));
        }
    }

    fn start_custom_sources_search(&mut self) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        if self.win.upgrade().is_some_and(|w| w.get_detail_is_fetching()) {
            return;
        }
        let Ok(detail) = self.db.get_book_detail(book_id) else {
            return;
        };
        let sources = self.db.list_custom_meta_sources().unwrap_or_default();
        if sources.is_empty() {
            self.show_toast("尚未新增第三方來源，請先於「設定」中新增");
            return;
        }
        let artists: Vec<String> = detail
            .tags
            .iter()
            .filter(|t| matches!(t.namespace, TagNamespace::Artist | TagNamespace::Group))
            .map(|t| t.name.clone())
            .collect();
        let title = detail.title.clone();
        let sha1 = detail.cover_sha1.clone();
        let pages = detail.page_count;
        let cfg = self.online_cfg();

        if let Some(win) = self.win.upgrade() {
            win.set_detail_is_fetching(true);
        }

        let spawn_res = std::thread::Builder::new()
            .name("dv-custom-search".to_string())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    let mut merged: Vec<FetchedMetadata> = Vec::new();
                    let mut last_err = None;
                    for src in sources.into_iter().filter(|s| s.enabled) {
                        match search_custom_source(&src, &title, &sha1, pages, &artists, &cfg) {
                            Ok(items) => merged.extend(items),
                            Err(e) => last_err = Some(e.to_string()),
                        }
                    }
                    merged.sort_by_key(|a| std::cmp::Reverse(a.confidence));
                    merged.truncate(3);
                    (merged, last_err)
                }));

                let _ = slint::invoke_from_event_loop(move || {
                    with_controller(|ctrl| {
                        if let Some(win) = ctrl.win.upgrade() {
                            win.set_detail_is_fetching(false);
                        }
                        match outcome {
                            Ok((merged, last_err)) => {
                                if !merged.is_empty() {
                                    ctrl.present_candidates(merged);
                                } else if let Some(err) = last_err {
                                    ctrl.show_toast(&format!("第三方來源查詢失敗：{err}"));
                                } else {
                                    ctrl.show_toast("自訂第三方來源均查無匹配候選");
                                }
                            }
                            Err(payload) => ctrl.show_toast(&format!(
                                "第三方來源查詢發生非預期異常（已寫入 crash.log）：{}",
                                format_panic_payload(payload.as_ref())
                            )),
                        }
                    });
                });
            });

        if let Err(e) = spawn_res {
            if let Some(win) = self.win.upgrade() {
                win.set_detail_is_fetching(false);
            }
            self.show_toast(&format!("無法啟動第三方來源查詢執行緒：{e}"));
        }
    }

    fn present_candidates(&mut self, list: Vec<FetchedMetadata>) {
        let ui_items: Vec<CandidateItem> = list
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let preview = m
                    .tags
                    .iter()
                    .take(8)
                    .map(|t| format!("{}:{}", t.namespace, t.name))
                    .collect::<Vec<_>>()
                    .join(", ");
                CandidateItem {
                    index: i as i32,
                    source_name: m.source_name.clone().into(),
                    confidence: m.confidence as i32,
                    title: m.title.clone().into(),
                    title_jp: m.title_jp.clone().into(),
                    page_count: m.page_count as i32,
                    source_url: m.source_url.clone().into(),
                    tag_preview: preview.into(),
                }
            })
            .collect();
        self.pending_candidates = list;
        if let Some(win) = self.win.upgrade() {
            win.set_detail_candidates(ModelRc::new(VecModel::from(ui_items)));
            win.set_detail_show_candidates(true);
        }
    }

    fn apply_online_candidate(&mut self, index: usize) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        let Some(meta) = self.pending_candidates.get(index).cloned() else {
            return;
        };
        self.persist_fetched_metadata(book_id, meta);
        if let Some(win) = self.win.upgrade() {
            win.set_detail_show_candidates(false);
        }
        self.show_toast("已套用候選元數據與完整標籤");
    }

    fn persist_fetched_metadata(&mut self, book_id: i64, mut meta: FetchedMetadata) {
        if let Some(dict) = &self.translation_dict {
            for t in &mut meta.tags {
                if let Some(zh) = dict.get(&(t.namespace, t.name.clone())) {
                    t.name_zh = Some(zh.clone());
                }
            }
        }
        let norm = normalize_title(&meta.title);
        let lang = (!meta.language_badge.is_empty()).then_some(meta.language_badge.as_str());
        let _ = self.db.apply_book_metadata(
            book_id,
            Some(&meta.title),
            Some(&meta.title_jp),
            Some(&norm),
            lang,
            Some(&meta.source_url),
            MetadataStatus::Tier2,
            &meta.tags,
            true,
        );
        self.open_book_detail(book_id);
        self.refresh_sidebar();
        self.refresh_library();
    }

    fn open_manual_tag_editor(&mut self) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        let Ok(detail) = self.db.get_book_detail(book_id) else {
            return;
        };
        self.editor_tags = detail
            .tags
            .iter()
            .map(|t| {
                let mut zh = (!t.name_zh.is_empty()).then(|| t.name_zh.clone());
                if zh.is_none()
                    && let Some(dict) = &self.translation_dict
                    && let Some(found) = dict.get(&(t.namespace, t.name.clone()))
                {
                    zh = Some(found.clone());
                }
                TagInput {
                    namespace: t.namespace,
                    name: t.name.clone(),
                    name_zh: zh,
                }
            })
            .collect();
        self.editor_ns = TagNamespace::Female;
        self.editor_tag_query.clear();
        self.editor_raw_filename = detail.raw_filename.clone();

        let lang_idx = language_badge_to_choice_index(&detail.language_badge, &self.editor_tags);
        let batch_text = format_tags_for_batch_text(&self.editor_tags);

        if let Some(win) = self.win.upgrade() {
            win.set_detail_manual_title(detail.title.into());
            win.set_detail_manual_title_jp(detail.title_jp.into());
            win.set_detail_manual_source_url(detail.source_url.into());
            win.set_detail_manual_lang_badge_index(lang_idx);
            win.set_detail_manual_selected_ns_index(self.editor_ns.to_editor_index());
            win.set_detail_manual_tag_input(slint::SharedString::new());
            win.set_detail_manual_batch_mode(false);
            win.set_detail_manual_tags(batch_text.into());
            self.sync_editor_chips_and_suggestions(&win);
            win.set_detail_show_manual_editor(true);
        }
    }

    fn sync_editor_chips_and_suggestions(&self, win: &MainWindow) {
        let groups = build_editor_tag_groups(&self.editor_tags);
        win.set_detail_manual_tag_count(self.editor_tags.len() as i32);
        win.set_detail_manual_editor_tag_groups(ModelRc::new(VecModel::from(groups)));

        let query = self.editor_tag_query.trim();
        let db_matches = if query.is_empty() {
            self.db
                .list_popular_tags(Some(self.editor_ns), 16)
                .unwrap_or_default()
        } else {
            self.db.autocomplete_tags(query, 24).unwrap_or_default()
        };
        let suggestions = build_tag_suggestions(
            self.editor_ns,
            query,
            &self.editor_tags,
            &db_matches,
            self.translation_dict.as_deref(),
            12,
        );
        let sug_rows = build_editor_suggestion_rows(&suggestions, self.editor_ns);
        win.set_detail_manual_suggestion_rows(ModelRc::new(VecModel::from(sug_rows)));
    }

    fn editor_select_namespace(&mut self, ns_idx: i32) {
        self.editor_ns = TagNamespace::from_editor_index(ns_idx);
        if let Some(win) = self.win.upgrade() {
            self.sync_editor_chips_and_suggestions(&win);
        }
    }

    fn editor_on_tag_input_changed(&mut self, text: &str) {
        self.editor_tag_query = text.to_string();
        if let Some(win) = self.win.upgrade() {
            self.sync_editor_chips_and_suggestions(&win);
        }
    }

    fn editor_push_unique_tags(&mut self, incoming: Vec<TagInput>) -> usize {
        let mut added = 0usize;
        for mut tag in incoming {
            if tag.name_zh.is_none()
                && let Some(dict) = &self.translation_dict
                && let Some(zh) = dict.get(&(tag.namespace, tag.name.clone()))
            {
                tag.name_zh = Some(zh.clone());
            }
            let exists = self
                .editor_tags
                .iter()
                .any(|t| t.namespace == tag.namespace && t.name == tag.name);
            if !exists {
                self.editor_tags.push(tag);
                added += 1;
            }
        }
        added
    }

    fn editor_add_tags_from_input(&mut self, raw: &str) {
        let parsed = parse_tag_entries(raw, self.editor_ns, self.translation_dict.as_deref());
        if parsed.is_empty() {
            return;
        }
        let added = self.editor_push_unique_tags(parsed);
        self.editor_tag_query.clear();
        if let Some(win) = self.win.upgrade() {
            win.set_detail_manual_tag_input(slint::SharedString::new());
            win.set_detail_manual_tags(format_tags_for_batch_text(&self.editor_tags).into());
            self.sync_editor_chips_and_suggestions(&win);
        }
        if added == 0 {
            self.show_toast("輸入的標籤已存在，無需重複加入");
        }
    }

    fn editor_pick_suggestion(&mut self, ns_str: &str, name: &str) {
        let ns = TagNamespace::from_str_loose(ns_str).unwrap_or(self.editor_ns);
        let parsed = parse_tag_entries(name, ns, self.translation_dict.as_deref());
        let _ = self.editor_push_unique_tags(parsed);
        self.editor_tag_query.clear();
        if let Some(win) = self.win.upgrade() {
            win.set_detail_manual_tag_input(slint::SharedString::new());
            win.set_detail_manual_tags(format_tags_for_batch_text(&self.editor_tags).into());
            self.sync_editor_chips_and_suggestions(&win);
        }
    }

    fn editor_remove_tag(&mut self, ns_str: &str, name: &str) {
        let ns = TagNamespace::from_str_loose(ns_str).unwrap_or(TagNamespace::Other);
        let target = name.trim().to_ascii_lowercase();
        self.editor_tags
            .retain(|t| !(t.namespace == ns && t.name == target));
        if let Some(win) = self.win.upgrade() {
            win.set_detail_manual_tags(format_tags_for_batch_text(&self.editor_tags).into());
            self.sync_editor_chips_and_suggestions(&win);
        }
    }

    fn editor_toggle_batch_mode(&mut self, to_batch: bool, batch_text: &str) {
        if !to_batch {
            // Leaving batch text mode -> parse batch text back into visual tag chips
            self.editor_tags = parse_tag_entries(
                batch_text,
                TagNamespace::Other,
                self.translation_dict.as_deref(),
            );
        }
        if let Some(win) = self.win.upgrade() {
            win.set_detail_manual_batch_mode(to_batch);
            win.set_detail_manual_tags(format_tags_for_batch_text(&self.editor_tags).into());
            self.sync_editor_chips_and_suggestions(&win);
        }
    }

    fn editor_parse_from_filename(&mut self) {
        if self.editor_raw_filename.trim().is_empty() {
            self.show_toast("此作品沒有可供解析的原始檔名");
            return;
        }
        let (parsed_title, parsed_tags, parsed_lang) =
            extract_draft_from_filename(&self.editor_raw_filename, self.translation_dict.as_deref());
        let added = self.editor_push_unique_tags(parsed_tags);
        if let Some(win) = self.win.upgrade() {
            if !parsed_title.trim().is_empty() {
                win.set_detail_manual_title(parsed_title.into());
            }
            if !parsed_lang.is_empty() {
                win.set_detail_manual_lang_badge_index(language_badge_to_choice_index(
                    &parsed_lang,
                    &self.editor_tags,
                ));
            }
            win.set_detail_manual_tags(format_tags_for_batch_text(&self.editor_tags).into());
            self.sync_editor_chips_and_suggestions(&win);
        }
        self.show_toast(&format!("已從檔名解析標題並補齊 {added} 個標籤"));
    }

    fn save_manual_metadata(
        &mut self,
        title: &str,
        title_jp: &str,
        source_url: &str,
        lang_badge_index: i32,
        batch_mode: bool,
        batch_text: &str,
    ) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        let trimmed_title = title.trim();
        if trimmed_title.is_empty() {
            self.show_toast("主標題不可為空");
            return;
        }

        let final_tags = if batch_mode {
            parse_tag_entries(
                batch_text,
                TagNamespace::Other,
                self.translation_dict.as_deref(),
            )
        } else {
            // Also sweep any unsubmitted text sitting in the tag input box so user edits aren't lost
            let mut tags = self.editor_tags.clone();
            if !self.editor_tag_query.trim().is_empty() {
                let extra = parse_tag_entries(
                    &self.editor_tag_query,
                    self.editor_ns,
                    self.translation_dict.as_deref(),
                );
                for t in extra {
                    if !tags
                        .iter()
                        .any(|e| e.namespace == t.namespace && e.name == t.name)
                    {
                        tags.push(t);
                    }
                }
            }
            tags
        };

        let norm = normalize_title(trimmed_title);
        let lang_badge = resolve_language_badge_choice(lang_badge_index, &final_tags);
        let _ = self.db.apply_book_metadata(
            book_id,
            Some(trimmed_title),
            Some(title_jp.trim()),
            Some(&norm),
            Some(&lang_badge),
            Some(source_url.trim()),
            MetadataStatus::Manual,
            &final_tags,
            true,
        );
        if let Some(win) = self.win.upgrade() {
            win.set_detail_show_manual_editor(false);
        }
        self.open_book_detail(book_id);
        self.refresh_sidebar();
        self.refresh_library();
        self.show_toast("已儲存作品元數據與標籤");
    }

    /// Load View B large cover from disk WebP immediately; returns `(image, needs_hidpi_upgrade)`
    /// where `needs_hidpi_upgrade` is true when the disk thumbnail is missing or narrower than
    /// the HiDPI display requirement (`target_width`), triggering an async archive cover decode.
    fn load_cover_image(&self, book_id: i64, rel_path: &str, target_width: u32) -> (Image, bool) {
        if !rel_path.is_empty() {
            let full = self.thumbs_dir.join(rel_path);
            if let Ok(bytes) = std::fs::read(full)
                && let Ok(decoded) = doujinvault_core::cache::decode_and_prescale(
                    doujinvault_core::archive::PagePayload::Encoded(bytes),
                    target_width,
                )
            {
                let needs_upgrade = decoded.width < target_width;
                return (decoded_to_slint_image(&decoded), needs_upgrade);
            }
        }
        if let Ok(mut cache) = self.thumb_cache.lock()
            && let Some(img) = cache.get(book_id)
        {
            let needs_upgrade = img.width < target_width;
            return (decoded_to_slint_image(&img), needs_upgrade);
        }
        (Image::default(), true)
    }

    // ── View C: Native Distraction-Free Reader ───────────────────────────────

    fn sync_reader_viewport_from_window(&mut self) {
        if let Some(win) = self.win.upgrade() {
            let dpi = win.window().scale_factor().clamp(0.5, 4.0);
            self.reader.dpi_scale = dpi;
            let phys = win.window().size();
            if phys.width > 0 && phys.height > 0 {
                let logical = phys.to_logical(dpi);
                self.reader.viewport_w = logical.width.max(320.0);
                self.reader.viewport_h = logical.height.max(240.0);
            }
            win.set_reader_dpi_scale(dpi);
        }
    }

    fn current_reader_render_config(&self) -> ReaderRenderConfig {
        ReaderRenderConfig::new(
            self.reader.viewport_w,
            self.reader.viewport_h,
            self.reader.dpi_scale,
            self.reader.view_mode,
            self.reader.zoom,
            self.settings.double_page_single_cover,
            self.settings.reader_resize_filter,
            self.settings.reader_upscale_small_pages,
            self.settings.reader_sharpen,
        )
    }

    fn publish_strip_render_config(&self, config: ReaderRenderConfig) {
        let mut strip_cfg = config;
        strip_cfg.view_mode = ViewMode::VerticalStrip;
        if let Ok(mut guard) = self.strip_render_config.lock() {
            *guard = strip_cfg;
        }
        self.strip_model
            .set_render_config_hash(strip_cfg.signature_hash());
    }

    fn clear_strip_jump_state(&mut self) {
        self.reader.pending_strip_target = None;
        self.reader.last_programmatic_strip_y = None;
        self.strip_scroll_timer.stop();
        self.strip_model.set_jump_focus(None);
    }

    fn apply_strip_scroll_to_page(&mut self, target_page: usize) {
        if let Some(win) = self.win.upgrade() {
            self.reader.suppress_strip_scroll_events = true;
            win.invoke_scroll_reader_strip_to_page(target_page as i32);
            self.reader.suppress_strip_scroll_events = false;
            self.reader.last_programmatic_strip_y = Some(win.invoke_get_reader_strip_scroll_y());
        }
    }

    fn scroll_strip_to_page(&mut self, target_page: usize, schedule_followup: bool) {
        if self.reader.view_mode != ViewMode::VerticalStrip || self.reader.active_book_id.is_none()
        {
            return;
        }
        let clamped = target_page.min(self.reader.page_count.saturating_sub(1));
        self.reader.pending_strip_target = Some(clamped);
        self.sync_reader_viewport_from_window();
        if schedule_followup {
            self.strip_model.set_jump_focus(Some(clamped));
        }
        self.apply_strip_scroll_to_page(clamped);

        if schedule_followup {
            let _ = slint::invoke_from_event_loop(move || {
                with_controller(|ctrl| ctrl.reapply_pending_strip_scroll(clamped, false));
            });
            self.strip_scroll_timer.start(
                slint::TimerMode::SingleShot,
                std::time::Duration::from_millis(16),
                move || {
                    with_controller(|ctrl| ctrl.reapply_pending_strip_scroll(clamped, true));
                },
            );
        }
    }

    fn reapply_pending_strip_scroll(&mut self, expected_target: usize, clear_focus: bool) {
        if self.reader.active_book_id.is_none()
            || self.reader.view_mode != ViewMode::VerticalStrip
            || self.reader.pending_strip_target != Some(expected_target)
        {
            return;
        }
        self.sync_reader_viewport_from_window();
        self.apply_strip_scroll_to_page(expected_target);
        if clear_focus {
            self.strip_model.set_jump_focus(None);
        }
    }

    fn on_reader_strip_scrolled(&mut self, scroll_y: f32, list_content_height: f32) {
        if self.reader.view_mode != ViewMode::VerticalStrip
            || self.reader.active_book_id.is_none()
            || self.reader.suppress_strip_scroll_events
        {
            return;
        }
        let page = self
            .strip_model
            .page_at_listview_scroll(
                scroll_y,
                list_content_height,
                self.reader.viewport_h,
                self.reader.viewport_w,
                self.reader.dpi_scale,
            )
            .min(self.reader.page_count.saturating_sub(1));

        if let Some(expected_y) = self.reader.last_programmatic_strip_y {
            if (scroll_y - expected_y).abs() <= 4.0 {
                return;
            }
            if self.strip_scroll_timer.running()
                && self.reader.pending_strip_target == Some(page)
            {
                // Initial layout pass just landed on the requested jump target; record its
                // actual ListView content-y and keep the jump anchor active until user scrolls.
                self.reader.last_programmatic_strip_y = Some(scroll_y);
                return;
            }
            // Genuine user scroll: release programmatic jump lock immediately.
            self.clear_strip_jump_state();
        }
        if page != self.reader.current_page {
            self.reader.current_page = page;
            if let Some(win) = self.win.upgrade() {
                win.set_reader_current_page(page as i32);
            }
        }
    }

    fn dispatch_reader_load(&mut self, force_solo_page: Option<usize>) {
        if self.reader.active_book_id.is_none() {
            return;
        }
        let config = self.current_reader_render_config();
        self.reader.last_render_config = config;
        self.publish_strip_render_config(config);

        let cur = self.reader.current_page;
        let gen_id = self.reader_gen.advance();
        let plan = plan_preload_indices_with_ahead(
            cur,
            self.reader.page_count,
            self.settings.clamped_preload_pages(),
        );
        let _ = self.reader_tx.send(ReaderCommand::LoadPages {
            pinned_page: cur,
            plan,
            render_config: config,
            force_solo_page,
            gen_id,
        });
    }

    fn schedule_reader_rerender(&mut self, delay_ms: u64) {
        if self.reader.active_book_id.is_none() {
            return;
        }
        self.reader_rerender_timer.start(
            slint::TimerMode::SingleShot,
            std::time::Duration::from_millis(delay_ms),
            || {
                with_controller(|ctrl| ctrl.run_debounced_reader_rerender());
            },
        );
    }

    fn run_debounced_reader_rerender(&mut self) {
        if self.reader.active_book_id.is_none() {
            return;
        }
        if let Some(win) = self.win.upgrade() {
            let dpi = win.window().scale_factor().clamp(0.5, 4.0);
            self.reader.dpi_scale = dpi;
            win.set_reader_dpi_scale(dpi);
        }
        let config = self.current_reader_render_config();
        let cur = self.reader.current_page;
        let cur_matches = self
            .page_cache
            .lock()
            .map(|c| c.contains_matching_config(cur, config.signature_hash(), None))
            .unwrap_or(false);
        if config == self.reader.last_render_config && cur_matches {
            return;
        }

        self.dispatch_reader_load(None);
    }

    fn on_reader_viewport_resized(&mut self, w: f32, h: f32) {
        let next_w = w.max(320.0);
        let next_h = h.max(240.0);
        let dpi = self
            .win
            .upgrade()
            .map(|win| {
                let sf = win.window().scale_factor().clamp(0.5, 4.0);
                win.set_reader_dpi_scale(sf);
                sf
            })
            .unwrap_or(self.reader.dpi_scale);

        let changed = (self.reader.viewport_w - next_w).abs() >= 0.5
            || (self.reader.viewport_h - next_h).abs() >= 0.5
            || (self.reader.dpi_scale - dpi).abs() >= 0.005;

        self.reader.viewport_w = next_w;
        self.reader.viewport_h = next_h;
        self.reader.dpi_scale = dpi;

        if self.reader.active_book_id.is_some() {
            self.recompute_reader_layout(false);
            if changed {
                if self.reader.view_mode == ViewMode::VerticalStrip
                    && let Some(target) = self.reader.pending_strip_target
                {
                    self.apply_strip_scroll_to_page(target);
                }
                self.schedule_reader_rerender(100);
            }
        }
    }

    fn open_reader_at_page(&mut self, start_page: usize) {
        let (Some(book_id), Some(path)) = (self.detail_book_id, self.detail_file_path.clone())
        else {
            return;
        };

        let _ = self.detail_thumb_tx.send(DetailThumbRequest::CloseBook);
        self.reader_rerender_timer.stop();
        self.clear_strip_jump_state();

        let gen_id = self.reader_gen.advance();
        self.reader.active_book_id = Some(book_id);
        self.reader.current_page = start_page;
        self.reader.view_mode = self.settings.default_view_mode;
        self.reader.zoom = 1.0;
        self.reader.pan_x = 0.0;
        self.reader.pending_anchor = ScrollAnchor::Top;
        self.reader.pending_anchor_applied = false;
        self.reader
            .navigator
            .set_sensitivity(self.settings.edge_sensitivity);

        let is_strip = self.reader.view_mode == ViewMode::VerticalStrip;
        if is_strip {
            self.reader.pending_strip_target = Some(start_page);
        }

        self.sync_reader_viewport_from_window();
        let render_config = self.current_reader_render_config();
        self.reader.last_render_config = render_config;
        self.strip_model.set_active(false);
        self.strip_model.set_page_count(0);
        self.publish_strip_render_config(render_config);

        let _ = self.reader_tx.send(ReaderCommand::OpenBook {
            book_id,
            path,
            start_page,
            render_config,
            preload_ahead: self.settings.clamped_preload_pages(),
            gen_id,
        });

        if let Some(win) = self.win.upgrade() {
            let book_title = win.get_detail_title();
            win.set_reader_book_title(book_title);
            win.set_reader_view_mode(mode_to_int(self.reader.view_mode));
            win.set_reader_current_page(start_page as i32);
            win.set_reader_zoom(1.0);
            win.set_reader_pan_x(0.0);
            win.set_reader_scroll_y(0.0);
            win.set_reader_edge_feedback(0);
            win.set_reader_primary_image(Image::default());
            win.set_reader_secondary_image(Image::default());
            win.set_reader_show_secondary(false);
            win.set_active_view(2);
            win.invoke_focus_reader_view();
        }
    }

    fn handle_reader_event(&mut self, event: ReaderEvent) {
        match event {
            ReaderEvent::BookOpened {
                book_id,
                page_count,
                format_badge,
            } => {
                if self.reader.active_book_id != Some(book_id) {
                    return;
                }
                self.reader.page_count = page_count.max(1);
                self.reader.current_page = self
                    .reader
                    .current_page
                    .min(self.reader.page_count.saturating_sub(1));
                let target = self.reader.current_page;
                let is_strip = self.reader.view_mode == ViewMode::VerticalStrip;
                if is_strip {
                    self.strip_model.set_jump_focus(Some(target));
                }
                self.strip_model.set_page_count(self.reader.page_count);
                self.strip_model.set_active(is_strip);
                if let Some(win) = self.win.upgrade() {
                    win.set_reader_total_pages(self.reader.page_count as i32);
                    win.set_reader_current_page(target as i32);
                    win.set_reader_format_badge(format_badge.into());
                }
                if is_strip {
                    self.scroll_strip_to_page(target, true);
                }
            }
            ReaderEvent::PageReady { page_index, gen_id } => {
                if !self.reader_gen.is_current(gen_id) {
                    return;
                }
                let aspect_changed = self.strip_model.notify_page_ready(page_index);
                if self.reader.view_mode == ViewMode::VerticalStrip {
                    if let Some(target) = self.reader.pending_strip_target
                        && ((aspect_changed && page_index < target) || page_index == target)
                    {
                        self.apply_strip_scroll_to_page(target);
                    }
                } else if page_index == self.reader.current_page
                    || (self.reader.view_mode == ViewMode::DoublePageRtl
                        && page_index == self.reader.current_page + 1)
                {
                    self.project_current_reader_page(true);
                }
            }
            ReaderEvent::Error(msg) => {
                self.show_toast(&msg);
                self.exit_reader();
            }
        }
    }

    fn project_current_reader_page(&mut self, apply_anchor: bool) {
        let cur = self.reader.current_page;
        let primary = self
            .page_cache
            .lock()
            .ok()
            .and_then(|mut c| c.get_with_key(cur));
        let Some((img, primary_key)) = primary else {
            return;
        };

        let show_double = self.reader.view_mode == ViewMode::DoublePageRtl
            && should_show_double_spread(
                cur,
                self.reader.page_count,
                img.is_wide_spread(),
                self.settings.double_page_single_cover,
            );

        let partner_entry = if show_double {
            self.page_cache
                .lock()
                .ok()
                .and_then(|mut c| c.get_with_key(cur + 1))
        } else {
            None
        };
        let partner_is_wide = partner_entry
            .as_ref()
            .is_some_and(|(next_img, _)| next_img.is_wide_spread());
        let secondary_opt = partner_entry.filter(|(next_img, _)| !next_img.is_wide_spread());

        let slint_primary = decoded_to_slint_image(&img);
        let (src_w, src_h) = if primary_key.source_width > 0 && primary_key.source_height > 0 {
            (primary_key.source_width, primary_key.source_height)
        } else {
            (img.width, img.height)
        };

        let (slint_secondary, has_secondary, double_dims) = match secondary_opt {
            Some((sec, sec_key)) => {
                let (sec_src_w, sec_src_h) = if sec_key.source_width > 0 && sec_key.source_height > 0 {
                    (sec_key.source_width, sec_key.source_height)
                } else {
                    (sec.width, sec.height)
                };
                let p_layout = compute_reader_page_layout(
                    src_w,
                    src_h,
                    self.reader.viewport_w,
                    self.reader.viewport_h,
                    self.reader.dpi_scale,
                    ViewMode::DoublePageRtl,
                    1.0,
                    true,
                );
                let s_layout = compute_reader_page_layout(
                    sec_src_w,
                    sec_src_h,
                    self.reader.viewport_w,
                    self.reader.viewport_h,
                    self.reader.dpi_scale,
                    ViewMode::DoublePageRtl,
                    1.0,
                    true,
                );
                let (pw, ph) = p_layout.snapped_logical_size(self.reader.dpi_scale);
                let (sw, sh) = s_layout.snapped_logical_size(self.reader.dpi_scale);
                (decoded_to_slint_image(&sec), true, Some((pw, ph, sw, sh)))
            }
            None => (Image::default(), false, None),
        };

        self.recompute_dims_for_image(src_w, src_h);
        if apply_anchor && !self.reader.pending_anchor_applied {
            let anchor = self.reader.pending_anchor;
            let metrics = self.reader.metrics();
            self.reader.navigator.apply_page_anchor(anchor, metrics);
            self.reader.pending_anchor_applied = true;
        }

        if let Some(win) = self.win.upgrade() {
            win.set_reader_current_page(cur as i32);
            win.set_reader_primary_image(slint_primary);
            win.set_reader_secondary_image(slint_secondary);
            win.set_reader_show_secondary(has_secondary);
            if let Some((pw, ph, sw, sh)) = double_dims {
                win.set_reader_double_primary_w(pw);
                win.set_reader_double_primary_h(ph);
                win.set_reader_double_secondary_w(sw);
                win.set_reader_double_secondary_h(sh);
            }
            win.set_reader_content_w(self.reader.content_w);
            win.set_reader_content_h(self.reader.content_h);
            win.set_reader_scroll_y(self.reader.navigator.scroll_y());
            win.set_reader_pan_x(self.reader.pan_x);
            win.set_reader_edge_feedback(feedback_to_int(self.reader.navigator.edge_feedback()));
        }

        // If `cur` was pre-rendered at half-width for double-page spread, but `cur + 1` turned out
        // to be a wide spread so `cur` is displayed solo, seamlessly upgrade `cur` to full 1:1 width.
        if self.reader.view_mode == ViewMode::DoublePageRtl
            && !has_secondary
            && partner_is_wide
            && primary_key.is_double_spread
        {
            self.dispatch_reader_load(Some(cur));
        }
    }

    fn recompute_reader_layout(&mut self, reset_anchor: bool) {
        let cur = self.reader.current_page;
        let primary = self
            .page_cache
            .lock()
            .ok()
            .and_then(|mut c| c.get_with_key(cur));
        let Some((img, primary_key)) = primary else {
            return;
        };
        let (src_w, src_h) = if primary_key.source_width > 0 && primary_key.source_height > 0 {
            (primary_key.source_width, primary_key.source_height)
        } else {
            (img.width, img.height)
        };
        self.recompute_dims_for_image(src_w, src_h);
        if reset_anchor {
            let m = self.reader.metrics();
            self.reader
                .navigator
                .apply_page_anchor(ScrollAnchor::Top, m);
        }

        let double_dims = if self.reader.view_mode == ViewMode::DoublePageRtl
            && should_show_double_spread(
                cur,
                self.reader.page_count,
                img.is_wide_spread(),
                self.settings.double_page_single_cover,
            ) {
            self.page_cache
                .lock()
                .ok()
                .and_then(|mut c| c.get_with_key(cur + 1))
                .filter(|(next_img, _)| !next_img.is_wide_spread())
                .map(|(sec, sec_key)| {
                    let (sec_src_w, sec_src_h) =
                        if sec_key.source_width > 0 && sec_key.source_height > 0 {
                            (sec_key.source_width, sec_key.source_height)
                        } else {
                            (sec.width, sec.height)
                        };
                    let p_layout = compute_reader_page_layout(
                        src_w,
                        src_h,
                        self.reader.viewport_w,
                        self.reader.viewport_h,
                        self.reader.dpi_scale,
                        ViewMode::DoublePageRtl,
                        1.0,
                        true,
                    );
                    let s_layout = compute_reader_page_layout(
                        sec_src_w,
                        sec_src_h,
                        self.reader.viewport_w,
                        self.reader.viewport_h,
                        self.reader.dpi_scale,
                        ViewMode::DoublePageRtl,
                        1.0,
                        true,
                    );
                    let (pw, ph) = p_layout.snapped_logical_size(self.reader.dpi_scale);
                    let (sw, sh) = s_layout.snapped_logical_size(self.reader.dpi_scale);
                    (pw, ph, sw, sh)
                })
        } else {
            None
        };

        if let Some(win) = self.win.upgrade() {
            if let Some((pw, ph, sw, sh)) = double_dims {
                win.set_reader_double_primary_w(pw);
                win.set_reader_double_primary_h(ph);
                win.set_reader_double_secondary_w(sw);
                win.set_reader_double_secondary_h(sh);
            }
            win.set_reader_content_w(self.reader.content_w);
            win.set_reader_content_h(self.reader.content_h);
            win.set_reader_scroll_y(self.reader.navigator.scroll_y());
            win.set_reader_zoom(self.reader.zoom);
            win.set_reader_pan_x(self.reader.pan_x);
        }
    }

    fn recompute_dims_for_image(&mut self, src_w: u32, src_h: u32) {
        let layout = compute_reader_page_layout(
            src_w,
            src_h,
            self.reader.viewport_w,
            self.reader.viewport_h,
            self.reader.dpi_scale,
            self.reader.view_mode,
            self.reader.zoom,
            false,
        );
        let (snapped_w, snapped_h) = layout.snapped_logical_size(self.reader.dpi_scale);
        self.reader.content_w = snapped_w;
        self.reader.content_h = snapped_h;
        let vp_w = self.reader.viewport_w.max(320.0);
        let max_pan = ((self.reader.content_w - vp_w) * 0.5).max(0.0);
        self.reader.pan_x = self.reader.pan_x.clamp(-max_pan, max_pan);
    }

    fn on_reader_wheel(&mut self, delta_y_px: f32, ctrl_held: bool, vp_w: f32, vp_h: f32) {
        self.reader.viewport_w = vp_w.max(320.0);
        self.reader.viewport_h = vp_h.max(240.0);

        if ctrl_held {
            let step = if delta_y_px > 0.0 { 0.12 } else { -0.12 };
            self.reader_zoom_by(step);
            return;
        }

        let down_ticks = -delta_y_px / 100.0;
        let now_ms = self.reader.now_ms();
        let metrics = self.reader.metrics();
        let action = self.reader.navigator.on_wheel(down_ticks, metrics, now_ms);

        match action {
            NavAction::ScrollTo { scroll_y, feedback } => {
                if let Some(win) = self.win.upgrade() {
                    win.set_reader_scroll_y(scroll_y);
                    win.set_reader_edge_feedback(feedback_to_int(feedback));
                }
            }
            NavAction::NoOp { feedback } => {
                if let Some(win) = self.win.upgrade() {
                    win.set_reader_edge_feedback(feedback_to_int(feedback));
                }
            }
            NavAction::NextPage { anchor } => {
                let next = self.compute_reader_flip_target(true);
                if next != self.reader.current_page {
                    self.reader_jump_to(next, anchor);
                }
            }
            NavAction::PrevPage { anchor } => {
                let prev = self.compute_reader_flip_target(false);
                if prev != self.reader.current_page {
                    self.reader_jump_to(prev, anchor);
                }
            }
        }
    }

    fn on_reader_drag(&mut self, dx: f32, dy: f32, vp_w: f32, vp_h: f32) {
        self.reader.viewport_w = vp_w.max(320.0);
        self.reader.viewport_h = vp_h.max(240.0);

        let max_pan = ((self.reader.content_w - self.reader.viewport_w) * 0.5).max(0.0);
        self.reader.pan_x = (self.reader.pan_x + dx).clamp(-max_pan, max_pan);

        let metrics = self.reader.metrics();
        let next_y = self.reader.navigator.scroll_y() - dy;
        self.reader.navigator.set_scroll_y(next_y, metrics);

        if let Some(win) = self.win.upgrade() {
            win.set_reader_pan_x(self.reader.pan_x);
            win.set_reader_scroll_y(self.reader.navigator.scroll_y());
            win.set_reader_edge_feedback(0);
        }
    }

    fn on_reader_edge_click(&mut self, is_right_edge: bool) {
        let go_next = match self.settings.reading_direction {
            ReadingDirection::Rtl => !is_right_edge,
            ReadingDirection::Ltr => is_right_edge,
        };
        self.reader_key_flip(go_next);
    }

    fn reader_key_flip(&mut self, next: bool) {
        let action = if next {
            self.reader.navigator.flip_next_key()
        } else {
            self.reader.navigator.flip_prev_key()
        };
        match action {
            NavAction::NextPage { anchor } => {
                let target = self.compute_reader_flip_target(true);
                if target != self.reader.current_page {
                    self.reader_jump_to(target, anchor);
                }
            }
            NavAction::PrevPage { anchor } => {
                let target = self.compute_reader_flip_target(false);
                if target != self.reader.current_page {
                    self.reader_jump_to(target, anchor);
                }
            }
            _ => {}
        }
    }

    fn compute_reader_flip_target(&self, going_next: bool) -> usize {
        if self.reader.view_mode != ViewMode::DoublePageRtl {
            return if going_next {
                (self.reader.current_page + 1).min(self.reader.page_count.saturating_sub(1))
            } else {
                self.reader.current_page.saturating_sub(1)
            };
        }
        let is_wide = self
            .page_cache
            .lock()
            .ok()
            .and_then(|mut c| c.get(self.reader.current_page))
            .is_some_and(|img| img.is_wide_spread());
        compute_double_page_target(
            self.reader.current_page,
            self.reader.page_count,
            is_wide,
            self.settings.double_page_single_cover,
            going_next,
        )
    }

    fn reader_jump_to(&mut self, target_page: usize, anchor: ScrollAnchor) {
        let clamped = target_page.min(self.reader.page_count.saturating_sub(1));
        self.reader.current_page = clamped;
        self.reader.pending_anchor = anchor;
        self.reader.pending_anchor_applied = false;
        self.reader.pan_x = 0.0;
        self.reader_rerender_timer.stop();

        if let Some(win) = self.win.upgrade() {
            let dpi = win.window().scale_factor().clamp(0.5, 4.0);
            self.reader.dpi_scale = dpi;
            win.set_reader_dpi_scale(dpi);
            win.set_reader_current_page(clamped as i32);
        }

        if self.reader.view_mode == ViewMode::VerticalStrip {
            self.scroll_strip_to_page(clamped, true);
            self.dispatch_reader_load(None);
        } else {
            self.dispatch_reader_load(None);
            self.project_current_reader_page(true);
        }
    }

    fn reader_zoom_by(&mut self, delta: f32) {
        self.reader.zoom = (self.reader.zoom + delta).clamp(0.25, 4.0);
        self.recompute_reader_layout(false);
        self.schedule_reader_rerender(100);
    }

    fn reader_zoom_reset(&mut self) {
        self.clear_strip_jump_state();
        self.strip_model.set_active(false);
        self.reader.zoom = 1.0;
        self.reader.pan_x = 0.0;
        self.reader.view_mode = ViewMode::FitWidth;
        self.reader_rerender_timer.stop();
        if let Some(win) = self.win.upgrade() {
            win.set_reader_view_mode(0);
        }
        self.recompute_reader_layout(true);
        self.dispatch_reader_load(None);
    }

    fn reader_set_mode(&mut self, mode: ViewMode) {
        self.clear_strip_jump_state();
        self.reader.view_mode = mode;
        self.reader.zoom = 1.0;
        self.reader.pan_x = 0.0;
        self.reader.pending_anchor = ScrollAnchor::Top;
        self.reader.pending_anchor_applied = false;
        self.reader_rerender_timer.stop();
        if let Some(win) = self.win.upgrade() {
            win.set_reader_view_mode(mode_to_int(mode));
        }
        if mode == ViewMode::VerticalStrip {
            self.sync_reader_viewport_from_window();
            let cur = self.reader.current_page;
            let config = self.current_reader_render_config();
            self.publish_strip_render_config(config);
            self.strip_model.set_jump_focus(Some(cur));
            self.strip_model.set_active(true);
            if let Some(win) = self.win.upgrade() {
                win.set_reader_current_page(cur as i32);
            }
            self.scroll_strip_to_page(cur, true);
            self.dispatch_reader_load(None);
        } else {
            self.strip_model.set_active(false);
            self.project_current_reader_page(true);
            self.dispatch_reader_load(None);
        }
    }

    fn reader_cycle_mode(&mut self) {
        let next = match self.reader.view_mode {
            ViewMode::FitWidth => ViewMode::FitHeight,
            ViewMode::FitHeight => ViewMode::DoublePageRtl,
            ViewMode::DoublePageRtl => ViewMode::VerticalStrip,
            ViewMode::VerticalStrip => ViewMode::FitWidth,
        };
        self.reader_set_mode(next);
    }

    fn reader_toggle_fullscreen(&mut self) {
        self.reader.is_fullscreen = !self.reader.is_fullscreen;
        if let Some(win) = self.win.upgrade() {
            win.window().set_fullscreen(self.reader.is_fullscreen);
        }
        self.schedule_reader_rerender(120);
    }

    fn exit_reader(&mut self) {
        self.reader_rerender_timer.stop();
        self.clear_strip_jump_state();
        let saved_book_id = self.reader.active_book_id.take();
        let saved_page = self.reader.current_page as u32;
        if let Some(bid) = saved_book_id {
            let _ = self.db.update_read_progress(bid, saved_page);
            self.grid_model.update_read_progress(bid, saved_page);
        }

        self.reader_gen.advance();
        let _ = self.reader_tx.send(ReaderCommand::CloseBook);
        if let Ok(mut cache) = self.page_cache.lock() {
            cache.clear();
        }
        self.strip_model.set_active(false);
        self.strip_model.set_page_count(0);

        if let Some(win) = self.win.upgrade() {
            if self.reader.is_fullscreen {
                self.reader.is_fullscreen = false;
                win.window().set_fullscreen(false);
            }
            win.invoke_scroll_reader_strip_to_page(0);
            win.set_reader_primary_image(Image::default());
            win.set_reader_secondary_image(Image::default());
            win.set_reader_show_secondary(false);
            win.set_reader_edge_feedback(0);
        }

        win_platform::trim_process_memory();

        if let Some(bid) = saved_book_id {
            self.open_book_detail(bid);
        } else if let Some(win) = self.win.upgrade() {
            win.set_active_view(0);
        }
        self.refresh_sidebar();
    }

    // ── Settings Methods ─────────────────────────────────────────────────────

    fn sync_settings_to_ui(&self) {
        let Some(win) = self.win.upgrade() else {
            return;
        };
        if let Ok(roots) = self.db.list_library_roots() {
            let items: Vec<LibraryRootItem> = roots
                .into_iter()
                .map(|r| LibraryRootItem {
                    id: r.id as i32,
                    path: r.path.into(),
                })
                .collect();
            win.set_settings_roots(ModelRc::new(VecModel::from(items)));
        }
        if let Ok(sources) = self.db.list_custom_meta_sources() {
            let items: Vec<CustomSourceItem> = sources
                .into_iter()
                .map(|s| CustomSourceItem {
                    id: s.id as i32,
                    name: s.name.into(),
                    url_template: s.search_url_template.into(),
                    api_key: s.api_key.into(),
                })
                .collect();
            win.set_settings_custom_sources(ModelRc::new(VecModel::from(items)));
        }
        win.set_settings_auto_scan_on_startup(self.settings.auto_scan_on_startup);
        win.set_settings_data_dir_path(self.data_dir.to_string_lossy().into_owned().into());
        win.set_has_batch_log(self.batch_log_path().is_file());

        win.set_settings_card_density(self.settings.card_density.to_index());
        win.set_settings_cover_fit(self.settings.cover_fit.to_index());
        win.set_settings_default_sort_order(self.settings.default_sort_order.to_index());
        win.set_settings_title_display_mode(self.settings.title_display_mode.to_index());
        win.set_settings_thumb_quality(self.settings.thumb_quality.to_index());
        self.refresh_thumb_cache_stats();

        win.set_settings_nh_api_key(self.settings.nhentai_api_key.clone().into());
        win.set_settings_offline_db(self.settings.offline_db_path.clone().into());
        win.set_settings_eh_dict(self.settings.eh_translation_path.clone().into());
        win.set_settings_proxy_mode(self.settings.proxy_mode.to_index());
        win.set_settings_proxy(self.settings.proxy_url.clone().into());
        win.set_settings_detected_proxy(describe_system_proxy().unwrap_or_default().into());
        win.set_settings_net_test_status(slint::SharedString::new());
        win.set_settings_net_test_ok(false);
        win.set_settings_batch_interval_preset(self.settings.batch_interval_preset.to_index());
        win.set_settings_auto_fallback_ehentai(self.settings.auto_fallback_ehentai);

        win.set_settings_view_mode(mode_to_int(self.settings.default_view_mode));
        win.set_settings_direction(match self.settings.reading_direction {
            ReadingDirection::Rtl => 0,
            ReadingDirection::Ltr => 1,
        });
        win.set_settings_sensitivity(self.settings.edge_sensitivity.to_index());
        win.set_settings_double_page_single_cover(self.settings.double_page_single_cover);
        win.set_settings_cache_mb(self.settings.page_cache_mb as i32);
        win.set_settings_preload_pages(self.settings.preload_pages.clamp(1, 4) as i32);
        win.set_settings_reader_resize_filter(self.settings.reader_resize_filter.to_index());
        win.set_settings_reader_upscale_small_pages(self.settings.reader_upscale_small_pages);
        win.set_settings_reader_sharpen(self.settings.reader_sharpen.to_index());
        win.set_settings_renderer_backend(self.settings.renderer_backend.to_index());
    }

    fn refresh_thumb_cache_stats(&self) {
        let Some(win) = self.win.upgrade() else {
            return;
        };
        let referenced = self
            .db
            .list_referenced_thumb_rel_paths()
            .unwrap_or_default();
        let stats = compute_thumb_cache_stats(&self.thumbs_dir, &referenced);
        let text = if stats.orphan_count > 0 {
            format!(
                "目前快取：{} 張縮圖，共 {}（含孤立縮圖 {} 張，{}）",
                stats.file_count,
                format_bytes(stats.total_bytes),
                stats.orphan_count,
                format_bytes(stats.orphan_bytes)
            )
        } else {
            format!(
                "目前快取：{} 張縮圖，共 {}（無孤立縮圖）",
                stats.file_count,
                format_bytes(stats.total_bytes)
            )
        };
        win.set_settings_thumb_cache_stats(text.into());
    }

    fn cleanup_orphan_thumbs_now(&mut self) {
        if self.thumb_rebuild_cancel.is_some() {
            self.show_toast("縮圖重建執行中，請稍候或先停止重建");
            return;
        }
        let referenced = match self.db.list_referenced_thumb_rel_paths() {
            Ok(set) => set,
            Err(e) => {
                self.show_toast(&format!("讀取縮圖索引失敗：{e}"));
                return;
            }
        };
        match cleanup_orphan_thumbnails(&self.thumbs_dir, &referenced) {
            Ok(rep) => {
                self.refresh_thumb_cache_stats();
                if rep.removed_files == 0 {
                    self.show_toast("目前沒有需要清理的孤立縮圖");
                } else {
                    self.show_toast(&format!(
                        "已清理 {} 張孤立縮圖，釋放 {}",
                        rep.removed_files,
                        format_bytes(rep.freed_bytes)
                    ));
                }
            }
            Err(e) => self.show_toast(&format!("清理孤立縮圖失敗：{e}")),
        }
    }

    fn toggle_rebuild_thumbnails(&mut self) {
        if let Some(cancel) = &self.thumb_rebuild_cancel {
            if !cancel.swap(true, Ordering::AcqRel) {
                self.show_toast("正在停止縮圖重建...");
                if let Some(win) = self.win.upgrade() {
                    win.set_settings_thumb_rebuild_status("正在停止縮圖重建...".into());
                }
            }
            return;
        }

        // Persist the currently selected thumbnail preset from Settings UI immediately so
        // clicking "重建縮圖快取" uses the user's chosen tier without an extra save step.
        if let Some(win) = self.win.upgrade() {
            let chosen_preset = ThumbQualityPreset::from_index(win.get_settings_thumb_quality());
            if self.settings.thumb_quality != chosen_preset {
                self.settings.thumb_quality = chosen_preset;
                let _ = self.db.save_settings(&self.settings);
            }
        }

        let preset = self.settings.thumb_quality;
        let cancel = Arc::new(AtomicBool::new(false));
        self.thumb_rebuild_cancel = Some(Arc::clone(&cancel));
        let db_path = self.db_path.clone();
        let thumbs_dir = self.thumbs_dir.clone();

        if let Some(win) = self.win.upgrade() {
            win.set_settings_is_rebuilding_thumbs(true);
            win.set_settings_thumb_rebuild_status(
                format!(
                    "正在以 {}px / Q{} 重建縮圖快取...",
                    preset.width(),
                    preset.webp_quality() as u32
                )
                .into(),
            );
        }

        let spawn_res = std::thread::Builder::new()
            .name("dv-thumb-rebuild".to_string())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    let (prog_tx, prog_rx) =
                        crossbeam_channel::bounded::<RebuildThumbsProgress>(32);
                    let _relay = std::thread::spawn(move || {
                        for p in prog_rx {
                            let status = format!(
                                "重建縮圖中 {}/{}（成功 {} / 失敗 {}）— {}",
                                p.processed, p.total, p.rebuilt, p.failed, p.current_file
                            );
                            let _ = slint::invoke_from_event_loop(move || {
                                with_controller(|ctrl| {
                                    if let Some(win) = ctrl.win.upgrade() {
                                        win.set_settings_thumb_rebuild_status(status.into());
                                    }
                                });
                            });
                        }
                    });

                    let res = Database::open(&db_path)
                        .map_err(doujinvault_core::error::CoreError::from)
                        .and_then(|bg_db| {
                            rebuild_thumbnails(
                                &bg_db,
                                &thumbs_dir,
                                preset,
                                Some(&prog_tx),
                                Some(&cancel),
                            )
                        });
                    drop(prog_tx);
                    res
                }));

                let _ = slint::invoke_from_event_loop(move || {
                    with_controller(|ctrl| {
                        ctrl.thumb_rebuild_cancel = None;
                        if let Some(win) = ctrl.win.upgrade() {
                            win.set_settings_is_rebuilding_thumbs(false);
                        }
                        match outcome {
                            Ok(Ok(rep)) => {
                                let state = if rep.cancelled { "已停止" } else { "完成" };
                                let msg = format!(
                                    "縮圖重建{state}（{}px / Q{}）：成功 {}/{}，失敗 {}",
                                    preset.width(),
                                    preset.webp_quality() as u32,
                                    rep.rebuilt,
                                    rep.total,
                                    rep.failed
                                );
                                if let Some(win) = ctrl.win.upgrade() {
                                    win.set_settings_thumb_rebuild_status(msg.clone().into());
                                }
                                ctrl.grid_model.invalidate_thumbs();
                                ctrl.refresh_thumb_cache_stats();
                                ctrl.show_toast(&msg);
                            }
                            Ok(Err(e)) => {
                                let msg = format!("重建縮圖失敗：{e}");
                                if let Some(win) = ctrl.win.upgrade() {
                                    win.set_settings_thumb_rebuild_status(msg.clone().into());
                                }
                                ctrl.show_toast(&msg);
                            }
                            Err(payload) => {
                                let msg = format!(
                                    "縮圖重建發生非預期異常（已寫入 crash.log）：{}",
                                    format_panic_payload(payload.as_ref())
                                );
                                if let Some(win) = ctrl.win.upgrade() {
                                    win.set_settings_thumb_rebuild_status(msg.clone().into());
                                }
                                ctrl.show_toast(&msg);
                            }
                        }
                    });
                });
            });

        if let Err(e) = spawn_res {
            self.thumb_rebuild_cancel = None;
            if let Some(win) = self.win.upgrade() {
                win.set_settings_is_rebuilding_thumbs(false);
                win.set_settings_thumb_rebuild_status(
                    format!("無法啟動重建縮圖執行緒：{e}").into(),
                );
            }
            self.show_toast(&format!("無法啟動重建縮圖執行緒：{e}"));
        }
    }

    fn test_network_from_settings(&mut self) {
        let Some(win) = self.win.upgrade() else {
            return;
        };
        if win.get_settings_is_testing_net() {
            return;
        }
        let proxy_mode = ProxyMode::from_index(win.get_settings_proxy_mode());
        let proxy_url = win.get_settings_proxy().to_string();
        let api_key = win.get_settings_nh_api_key().to_string();

        // Refresh detected system proxy in case user toggled OS proxy while Settings is open
        win.set_settings_detected_proxy(describe_system_proxy().unwrap_or_default().into());

        if let Err(e) = validate_proxy_settings(proxy_mode, &proxy_url) {
            win.set_settings_net_test_ok(false);
            win.set_settings_net_test_status(e.to_string().into());
            return;
        }

        let cfg = OnlineFetchConfig::from_settings(&api_key, proxy_mode, &proxy_url);
        win.set_settings_is_testing_net(true);
        win.set_settings_net_test_ok(false);
        win.set_settings_net_test_status("正在測試 HTTPS 連線...".into());

        let spawn_res = std::thread::Builder::new()
            .name("dv-net-probe".to_string())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    test_network_connectivity(&cfg)
                }));
                let _ = slint::invoke_from_event_loop(move || {
                    with_controller(|ctrl| {
                        if let Some(w) = ctrl.win.upgrade() {
                            w.set_settings_is_testing_net(false);
                            match outcome {
                                Ok(Ok(msg)) => {
                                    w.set_settings_net_test_ok(true);
                                    w.set_settings_net_test_status(msg.into());
                                }
                                Ok(Err(e)) => {
                                    w.set_settings_net_test_ok(false);
                                    w.set_settings_net_test_status(e.to_string().into());
                                }
                                Err(payload) => {
                                    w.set_settings_net_test_ok(false);
                                    w.set_settings_net_test_status(
                                        format!(
                                            "連線測試發生非預期異常（已寫入 crash.log）：{}",
                                            format_panic_payload(payload.as_ref())
                                        )
                                        .into(),
                                    );
                                }
                            }
                        }
                    });
                });
            });

        if let Err(e) = spawn_res {
            win.set_settings_is_testing_net(false);
            win.set_settings_net_test_ok(false);
            win.set_settings_net_test_status(format!("無法啟動連線測試執行緒：{e}").into());
        }
    }

    fn save_settings_from_ui(&mut self) {
        let Some(win) = self.win.upgrade() else {
            return;
        };
        let proxy_mode = ProxyMode::from_index(win.get_settings_proxy_mode());
        let proxy_url = win.get_settings_proxy().trim().to_string();

        if let Err(e) = validate_proxy_settings(proxy_mode, &proxy_url) {
            win.set_settings_net_test_ok(false);
            win.set_settings_net_test_status(e.to_string().into());
            self.show_toast(&e.to_string());
            return;
        }

        let prev_default_sort = self.settings.default_sort_order;
        let prev_filter = self.settings.reader_resize_filter;
        let prev_upscale = self.settings.reader_upscale_small_pages;
        let prev_sharpen = self.settings.reader_sharpen;
        let prev_double_cover = self.settings.double_page_single_cover;
        let prev_backend = self.settings.renderer_backend;

        self.settings.auto_scan_on_startup = win.get_settings_auto_scan_on_startup();
        self.settings.card_density = CardDensity::from_index(win.get_settings_card_density());
        self.settings.cover_fit = CoverFit::from_index(win.get_settings_cover_fit());
        self.settings.default_sort_order =
            SortOrder::from_index(win.get_settings_default_sort_order());
        self.settings.title_display_mode =
            TitleDisplayMode::from_index(win.get_settings_title_display_mode());
        self.settings.thumb_quality =
            ThumbQualityPreset::from_index(win.get_settings_thumb_quality());

        self.settings.nhentai_api_key = win.get_settings_nh_api_key().trim().to_string();
        self.settings.offline_db_path = win.get_settings_offline_db().trim().to_string();
        self.settings.eh_translation_path = win.get_settings_eh_dict().trim().to_string();
        self.settings.proxy_mode = proxy_mode;
        self.settings.proxy_url = proxy_url;
        self.settings.batch_interval_preset =
            BatchIntervalPreset::from_index(win.get_settings_batch_interval_preset());
        self.settings.auto_fallback_ehentai = win.get_settings_auto_fallback_ehentai();

        self.settings.default_view_mode = mode_from_int(win.get_settings_view_mode());
        self.settings.reading_direction = if win.get_settings_direction() == 1 {
            ReadingDirection::Ltr
        } else {
            ReadingDirection::Rtl
        };
        self.settings.edge_sensitivity = EdgeSensitivity::from_index(win.get_settings_sensitivity());
        self.settings.double_page_single_cover = win.get_settings_double_page_single_cover();
        self.settings.page_cache_mb = win.get_settings_cache_mb().clamp(128, 1024) as u32;
        self.settings.preload_pages = win.get_settings_preload_pages().clamp(1, 4) as u8;
        self.settings.reader_resize_filter =
            ReaderResizeFilter::from_index(win.get_settings_reader_resize_filter());
        self.settings.reader_upscale_small_pages = win.get_settings_reader_upscale_small_pages();
        self.settings.reader_sharpen =
            ReaderSharpenLevel::from_index(win.get_settings_reader_sharpen());
        self.settings.renderer_backend =
            RendererBackend::from_index(win.get_settings_renderer_backend());

        if let Err(e) = self.db.save_settings(&self.settings) {
            self.show_toast(&format!("儲存偏好設定失敗：{e}"));
            return;
        }

        // Apply appearance settings live immediately
        win.set_library_card_density(self.settings.card_density.to_index());
        win.set_library_cover_fit(self.settings.cover_fit.to_index());
        self.grid_model.set_prefer_jp_title(
            self.settings.title_display_mode == TitleDisplayMode::PreferJapanese,
        );
        self.apply_grid_layout(self.last_grid_width);

        if self.settings.default_sort_order != prev_default_sort {
            self.sort = self.settings.default_sort_order;
            win.set_sort_order(self.sort.to_index());
            self.refresh_library();
        }

        // Apply reader settings live
        self.reader
            .navigator
            .set_sensitivity(self.settings.edge_sensitivity);
        let _ = self.reader_tx.send(ReaderCommand::UpdateCacheCap {
            max_bytes: self.settings.clamped_cache_bytes(),
            pinned_page: self.reader.active_book_id.map(|_| self.reader.current_page),
        });

        let render_quality_changed = self.settings.reader_resize_filter != prev_filter
            || self.settings.reader_upscale_small_pages != prev_upscale
            || self.settings.reader_sharpen != prev_sharpen
            || self.settings.double_page_single_cover != prev_double_cover;

        if render_quality_changed {
            let new_config = self.current_reader_render_config();
            if let Ok(mut cache) = self.page_cache.lock() {
                if self.reader.active_book_id.is_some() {
                    let cur = self.reader.current_page;
                    cache.invalidate_mismatched_config(new_config.signature_hash(), &[cur, cur + 1]);
                } else {
                    cache.clear();
                }
            }
            if self.reader.active_book_id.is_some() {
                self.dispatch_reader_load(None);
            }
        } else if self.reader.active_book_id.is_some() {
            self.project_current_reader_page(false);
        }

        win.set_settings_show_zip_confirm(false);
        win.set_show_settings(false);
        if self.settings.renderer_backend != prev_backend {
            self.show_toast("偏好設定已儲存（切換渲染引擎後端將於下次重啟程式後生效）");
        } else {
            self.show_toast("偏好設定已儲存並立即生效");
        }
    }

    fn apply_eh_translation_now(&mut self) {
        let path_str = self
            .win
            .upgrade()
            .map(|w| w.get_settings_eh_dict().to_string())
            .unwrap_or_else(|| self.settings.eh_translation_path.clone());
        if path_str.trim().is_empty() {
            self.show_toast("請先選擇 EhTagTranslation 的 db.text.json 檔案");
            return;
        }
        match load_eh_translation_file(&PathBuf::from(&path_str)) {
            Ok(dict) => {
                let updated = self.db.apply_tag_translations(&dict).unwrap_or(0);
                self.translation_dict = Some(Arc::new(dict));
                self.settings.eh_translation_path = path_str;
                let _ = self.db.save_settings(&self.settings);
                self.refresh_sidebar();
                self.show_toast(&format!("中文標籤字典已載入，更新了 {updated} 筆標籤翻譯"));
            }
            Err(e) => self.show_toast(&format!("字典讀取失敗：{e}")),
        }
    }

    fn start_offline_batch_match(&mut self) {
        let offline_path = self
            .win
            .upgrade()
            .map(|w| w.get_settings_offline_db().to_string())
            .unwrap_or_else(|| self.settings.offline_db_path.clone());
        if offline_path.trim().is_empty() {
            self.show_toast("請先選擇離線元資料庫 (api_dump.sqlite)");
            return;
        }
        let db_path = self.db_path.clone();
        let dict = self.translation_dict.clone();
        self.show_toast("正在背景執行離線元數據秒配...");

        let spawn_res = std::thread::Builder::new()
            .name("dv-offline-match".to_string())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    Database::open(&db_path)
                        .map_err(|e| {
                            doujinvault_core::error::MetadataError::OfflineDb(e.to_string())
                        })
                        .and_then(|mut bg_db| {
                            run_offline_batch_match(
                                &mut bg_db,
                                &PathBuf::from(&offline_path),
                                dict.as_deref(),
                            )
                        })
                }));
                let _ = slint::invoke_from_event_loop(move || {
                    with_controller(|ctrl| match outcome {
                        Ok(Ok(sum)) => {
                            let msg = format!(
                                "離線秒配完成：掃描 {} 本未匹配，成功補齊 {} 本",
                                sum.scanned_unmatched, sum.matched_count
                            );
                            ctrl.set_persistent_task_result(&msg, 1);
                            ctrl.show_toast(&msg);
                            ctrl.refresh_sidebar();
                            ctrl.refresh_library();
                        }
                        Ok(Err(e)) => {
                            let msg = format!("離線秒配失敗：{e}");
                            ctrl.set_persistent_task_result(&msg, 2);
                            ctrl.show_toast(&msg);
                        }
                        Err(payload) => {
                            let msg = format!(
                                "離線秒配發生非預期異常（已寫入 crash.log）：{}",
                                format_panic_payload(payload.as_ref())
                            );
                            ctrl.set_persistent_task_result(&msg, 2);
                            ctrl.show_toast(&msg);
                        }
                    });
                });
            });

        if let Err(e) = spawn_res {
            self.show_toast(&format!("無法啟動離線秒配執行緒：{e}"));
        }
    }
}
