//! Application controller bridging Slint UI callbacks with `doujinvault-core`
//! and background `std::thread` workers (zero polling, zero `tokio`).

mod batch_select;
mod bindings;
mod bookmarks;
mod data_dir;
mod detail;
mod duplicates;
mod library;
mod offline_meta;
mod online_meta;
mod reader;
mod reader_extras;
mod reader_nav;
mod settings;
mod tag_editor;
mod tasks;

use crate::folder_watcher::FolderWatcher;
use crate::models::{
    BookGridRowModel, DetailThumbRowModel, StripPageModel, decoded_to_slint_image,
};
use crate::system_fonts::InstalledFontFamily;
use crate::win_platform;
use crate::workers::{
    DetailThumbEvent, DetailThumbRequest, ReaderCommand, spawn_detail_thumb_worker,
    spawn_reader_worker, spawn_thumb_worker,
};
use crate::{MainWindow, Tokens};
use crossbeam_channel::Sender;
use doujinvault_core::cache::{
    GenerationCounter, PageCache, ReaderRenderConfig, ThumbCache, compute_detail_page_thumb_width,
    compute_grid_thumb_decode_width,
};
use doujinvault_core::db::Database;
use doujinvault_core::metadata::eh_translation::load_eh_translation_file;
use doujinvault_core::metadata::filename_parser::{
    infer_artists_from_parent_dir, parse_doujin_filename, split_artist_names,
};
use doujinvault_core::metadata::language_tag_to_badge;
use doujinvault_core::metadata::offline_db::default_sidecar_path;
use doujinvault_core::metadata::online_fetcher::{
    FetchedMetadata, OnlineFetchConfig, has_hanzi, normalize_artists,
};
use doujinvault_core::model::{
    AppSettings, LibraryScope, MetadataStatus, ReadingDirection, SortDirection, SortOrder,
    TagInput, TagNamespace, TaxonomyCategory, TaxonomySort, ViewMode, WindowGeometry,
};
use doujinvault_core::reader_nav::{ReaderNavigator, ScrollAnchor, ViewportMetrics};
use doujinvault_core::scanner::{DataDirSource, ResolvedDataDir};
use doujinvault_server::LanServerHandle;
use slint::winit_030::{EventResult, WinitWindowAccessor, winit};
use slint::{ComponentHandle, ModelRc, PhysicalPosition, PhysicalSize, Weak};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::rc::Rc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

pub(super) const LAST_BATCH_SUMMARY_KEY: &str = "last_batch_summary";
pub(super) const LAST_BATCH_KIND_KEY: &str = "last_batch_status_kind";
pub(super) const PROGRESS_THROTTLE_MS: u64 = 100;
const IDLE_CACHE_TRIM_SECS: u64 = 60;

thread_local! {
    static CONTROLLER: RefCell<Option<Rc<RefCell<AppController>>>> = const { RefCell::new(None) };
}

pub(super) fn with_controller(f: impl FnOnce(&mut AppController)) {
    CONTROLLER.with(|slot| {
        let Some(rc) = slot.borrow().as_ref().cloned() else {
            return;
        };
        match rc.try_borrow_mut() {
            Ok(mut ctrl) => f(&mut ctrl),
            Err(err) => {
                eprintln!("[dv-controller] skipped re-entrant borrow: {err}");
            }
        }
    });
}

/// Variant of `with_controller` for UI callbacks that resets the idle memory-trim timer.
pub(super) fn with_user_controller(f: impl FnOnce(&mut AppController)) {
    with_controller(|ctrl| {
        ctrl.touch_user_activity();
        f(ctrl);
    });
}

pub(super) fn format_panic_payload(payload: &(dyn std::any::Any + Send)) -> String {
    if let Some(s) = payload.downcast_ref::<&str>() {
        (*s).to_string()
    } else if let Some(s) = payload.downcast_ref::<String>() {
        s.clone()
    } else {
        "未知內部異常".to_string()
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub(super) enum CandidateSearchSource {
    #[default]
    Nhentai,
    EHentai,
    OfflineDb,
    Custom,
}

impl CandidateSearchSource {
    pub(super) fn label(self) -> &'static str {
        match self {
            Self::Nhentai => "nhentai",
            Self::EHentai => "E-Hentai",
            Self::OfflineDb => "離線元資料庫",
            Self::Custom => "第三方來源",
        }
    }
}

pub(super) struct DetailSearchInputs {
    pub(super) primary_title: String,
    pub(super) extra_titles: Vec<String>,
    pub(super) artists: Vec<String>,
    pub(super) lang_badge: String,
    pub(super) suggested_keyword: String,
}

pub(super) fn resolve_detail_search_inputs(
    detail: &doujinvault_core::model::BookDetail,
) -> DetailSearchInputs {
    let mut primary_title = detail.title.trim().to_string();
    let mut extra_titles: Vec<String> = Vec::new();
    let mut push_extra = |t: &str, current_primary: &str| {
        let trimmed = t.trim();
        if !trimmed.is_empty()
            && !trimmed.eq_ignore_ascii_case(current_primary)
            && !extra_titles.iter().any(|e| e.eq_ignore_ascii_case(trimmed))
        {
            extra_titles.push(trimmed.to_string());
        }
    };

    let mut raw_artists: Vec<String> = detail
        .tags
        .iter()
        .filter(|t| matches!(t.namespace, TagNamespace::Artist | TagNamespace::Group))
        .flat_map(|t| split_artist_names(&t.name))
        .collect();
    let mut lang_badge = detail
        .tags
        .iter()
        .find_map(|t| {
            (t.namespace == TagNamespace::Language)
                .then(|| language_tag_to_badge(&t.name))
                .flatten()
                .map(ToString::to_string)
        })
        .unwrap_or_default();

    // Always parse `raw_filename` (even for Tier2 books!) so original Japanese titles,
    // volume numbers (e.g. `彼女催眠 1`), and original author/circle tags are never lost
    // when re-matching a previously mis-matched Tier2 book.
    if !detail.raw_filename.trim().is_empty() {
        let parsed = parse_doujin_filename(&detail.raw_filename);
        let parsed_title = parsed.title.trim();
        if !parsed_title.is_empty() {
            let prefer_filename_title = matches!(
                detail.metadata_status,
                MetadataStatus::Tier0 | MetadataStatus::Unmatched
            ) || (has_hanzi(parsed_title)
                && !has_hanzi(&primary_title))
                || (ends_with_ascii_digit(parsed_title) && !ends_with_ascii_digit(&primary_title));
            if prefer_filename_title {
                let prev = std::mem::replace(&mut primary_title, parsed_title.to_string());
                push_extra(&prev, &primary_title);
            } else {
                push_extra(parsed_title, &primary_title);
            }
        }
        raw_artists.extend(parsed.artists);
        if let Some(group) = parsed.group {
            raw_artists.push(group);
        }
        if lang_badge.is_empty() && !parsed.language_badge.is_empty() {
            lang_badge = parsed.language_badge;
        }
    }

    push_extra(&detail.title_jp, &primary_title);
    if !detail.file_path.trim().is_empty() {
        raw_artists.extend(infer_artists_from_parent_dir(std::path::Path::new(
            &detail.file_path,
        )));
    }
    let artists = normalize_artists(&raw_artists);
    let suggested_keyword = primary_title.clone();

    DetailSearchInputs {
        primary_title,
        extra_titles,
        artists,
        lang_badge,
        suggested_keyword,
    }
}

fn ends_with_ascii_digit(s: &str) -> bool {
    s.trim_end()
        .chars()
        .last()
        .is_some_and(|c| c.is_ascii_digit())
}

pub(super) struct ReaderSession {
    pub(super) active_book_id: Option<i64>,
    pub(super) page_count: usize,
    pub(super) current_page: usize,
    pub(super) view_mode: ViewMode,
    pub(super) reading_direction: ReadingDirection,
    pub(super) double_page_offset: u8,
    pub(super) double_page_single_cover: bool,
    pub(super) strip_width_px: u32,
    pub(super) bookmarked_pages: HashSet<u32>,
    pub(super) drawer_open: bool,
    pub(super) slideshow_active: bool,
    pub(super) end_of_book_armed_at: Option<Instant>,
    pub(super) has_prev_book: bool,
    pub(super) has_next_book: bool,
    pub(super) zoom: f32,
    pub(super) pan_x: f32,
    pub(super) viewport_w: f32,
    pub(super) viewport_h: f32,
    pub(super) dpi_scale: f32,
    pub(super) content_w: f32,
    pub(super) content_h: f32,
    pub(super) navigator: ReaderNavigator,
    pub(super) pending_anchor: ScrollAnchor,
    pub(super) pending_anchor_applied: bool,
    pub(super) pending_strip_target: Option<usize>,
    pub(super) last_programmatic_strip_y: Option<f32>,
    pub(super) suppress_strip_scroll_events: bool,
    pub(super) started_at: Instant,
    pub(super) is_fullscreen: bool,
    pub(super) last_render_config: ReaderRenderConfig,
    pub(super) last_saved_progress: Option<(i64, u32)>,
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
        )
        .with_strip_width_px(settings.clamped_strip_width_px());
        Self {
            active_book_id: None,
            page_count: 1,
            current_page: 0,
            view_mode: settings.default_view_mode,
            reading_direction: settings.reading_direction,
            double_page_offset: 0,
            double_page_single_cover: settings.double_page_single_cover,
            strip_width_px: settings.clamped_strip_width_px(),
            bookmarked_pages: HashSet::new(),
            drawer_open: false,
            slideshow_active: false,
            end_of_book_armed_at: None,
            has_prev_book: false,
            has_next_book: false,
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
            last_saved_progress: None,
        }
    }

    pub(super) fn now_ms(&self) -> u64 {
        self.started_at.elapsed().as_millis() as u64
    }

    pub(super) fn metrics(&self) -> ViewportMetrics {
        ViewportMetrics::new(self.content_h, self.viewport_h)
    }
}

pub struct AppController {
    pub(super) win: Weak<MainWindow>,
    pub(super) data_dir: PathBuf,
    pub(super) data_dir_source: DataDirSource,
    pending_data_dir_target: Option<data_dir::PendingDataDirChange>,
    pub(super) is_migrating_data_dir: bool,
    pub(super) data_dir_status_text: String,
    pub(super) db_path: PathBuf,
    pub(super) thumbs_dir: PathBuf,
    pub(super) db: Database,
    pub(super) settings: AppSettings,
    pub(super) installed_fonts: Vec<InstalledFontFamily>,
    pub(super) translation_dict: Option<Arc<HashMap<(TagNamespace, String), String>>>,

    // View A: Library
    pub(super) search_text: String,
    pub(super) scope: LibraryScope,
    pub(super) sort: SortOrder,
    pub(super) sort_dir: SortDirection,
    pub(super) autocomplete_tokens: Vec<String>,
    pub(super) selection_mode: bool,
    pub(super) selected_ids: HashSet<i64>,
    pub(super) last_selected_book_id: Option<i64>,
    pub(super) pending_drop_paths: Vec<PathBuf>,
    pub(super) drop_debounce_timer: slint::Timer,
    pub(super) folder_watcher: Option<FolderWatcher>,
    pub(super) lan_server: Option<LanServerHandle>,
    pub(super) last_grid_width: i32,
    pub(super) is_scanning: bool,
    pub(super) scan_cancel: Option<Arc<AtomicBool>>,
    pub(super) offline_match_cancel: Option<Arc<AtomicBool>>,
    pub(super) offline_index_cancel: Option<Arc<AtomicBool>>,
    pub(super) thumb_stats_in_flight: bool,
    pub(super) batch_cancel: Option<Arc<AtomicBool>>,
    pub(super) thumb_rebuild_cancel: Option<Arc<AtomicBool>>,
    pub(super) grid_model: Rc<BookGridRowModel>,
    pub(super) thumb_cache: Arc<Mutex<ThumbCache>>,

    // View D: Taxonomy Directory
    pub(super) taxonomy_category: TaxonomyCategory,
    pub(super) taxonomy_sort: TaxonomySort,
    pub(super) taxonomy_filter: String,

    // View B: Detail
    pub(super) detail_book_id: Option<i64>,
    pub(super) detail_file_path: Option<PathBuf>,
    pub(super) detail_title: String,
    pub(super) detail_source_url: String,
    pub(super) detail_prev_book_id: Option<i64>,
    pub(super) detail_next_book_id: Option<i64>,
    pub(super) detail_gen: u64,
    pub(super) detail_thumb_model: Rc<DetailThumbRowModel>,
    pub(super) detail_thumb_tx: Sender<DetailThumbRequest>,
    pub(super) pending_candidates: Vec<FetchedMetadata>,
    pub(super) pending_candidates_book_id: Option<i64>,
    pub(super) pending_candidates_source: CandidateSearchSource,
    pub(super) editor_tags: Vec<TagInput>,
    pub(super) editor_ns: TagNamespace,
    pub(super) editor_tag_query: String,
    pub(super) editor_raw_filename: String,

    // View C: Reader
    pub(super) page_cache: Arc<Mutex<PageCache>>,
    pub(super) reader_gen: Arc<GenerationCounter>,
    pub(super) reader_tx: Sender<ReaderCommand>,
    pub(super) strip_model: Rc<StripPageModel>,
    pub(super) strip_render_config: Arc<Mutex<ReaderRenderConfig>>,
    pub(super) reader: ReaderSession,

    // Single-shot timers only (zero periodic polling when idle)
    pub(super) toast_timer: slint::Timer,
    pub(super) search_debounce_timer: slint::Timer,
    pub(super) startup_scan_timer: slint::Timer,
    pub(super) reader_rerender_timer: slint::Timer,
    pub(super) strip_scroll_timer: slint::Timer,
    pub(super) progress_save_timer: slint::Timer,
    pub(super) slideshow_timer: slint::Timer,
    pub(super) idle_trim_timer: slint::Timer,
    pub(super) caches_trimmed_for_idle: bool,
}

fn build_strip_requester(
    reader_tx: Sender<ReaderCommand>,
    reader_gen: Arc<GenerationCounter>,
    strip_render_config: Arc<Mutex<ReaderRenderConfig>>,
) -> impl Fn(usize) + 'static {
    move |page_idx| {
        let gen_id = reader_gen.current();
        let mut cfg = strip_render_config
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .to_owned();
        cfg.view_mode = ViewMode::VerticalStrip;
        let _ = reader_tx.try_send(ReaderCommand::LoadPages {
            pinned_page: page_idx,
            plan: vec![page_idx],
            render_config: cfg,
            force_solo_page: None,
            gen_id,
        });
    }
}

pub fn init_and_bind(
    window: &MainWindow,
    resolved_data_dir: ResolvedDataDir,
) -> anyhow::Result<()> {
    let data_dir = resolved_data_dir.path;
    let data_dir_source = resolved_data_dir.source;
    std::fs::create_dir_all(&data_dir)?;
    let db_path = data_dir.join("doujinvault.sqlite");
    let thumbs_dir = data_dir.join("thumbs");
    std::fs::create_dir_all(&thumbs_dir)?;

    let db = Database::open(&db_path)?;
    let settings = db.load_settings()?;
    let translation_dict = (!settings.eh_translation_path.trim().is_empty())
        .then(|| load_eh_translation_file(&PathBuf::from(&settings.eh_translation_path)).ok())
        .flatten()
        .map(Arc::new);

    let thumb_cache = Arc::new(Mutex::new(ThumbCache::new(ThumbCache::DEFAULT_CAPACITY)));
    let page_cache = Arc::new(Mutex::new(PageCache::new(settings.clamped_cache_bytes())));
    let reader_gen = Arc::new(GenerationCounter::new());

    let thumb_tx = spawn_thumb_worker(thumbs_dir.clone(), Arc::clone(&thumb_cache), |book_id| {
        let _ = slint::invoke_from_event_loop(move || {
            with_controller(|ctrl| ctrl.grid_model.on_thumb_ready(book_id));
        });
    });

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

    let reader_tx =
        spawn_reader_worker(Arc::clone(&page_cache), Arc::clone(&reader_gen), |event| {
            let _ = slint::invoke_from_event_loop(move || {
                with_controller(|ctrl| ctrl.handle_reader_event(event));
            });
        });

    let initial_dpi = window.window().scale_factor();
    let grid_model = BookGridRowModel::new(Arc::clone(&thumb_cache), thumb_tx);
    grid_model.set_title_mode(settings.title_display_mode);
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
    strip_model.set_requester(build_strip_requester(
        reader_tx.clone(),
        Arc::clone(&reader_gen),
        Arc::clone(&strip_render_config),
    ));

    window.set_grid_rows(ModelRc::from(grid_model.clone()));
    window.set_detail_thumb_rows(ModelRc::from(detail_thumb_model.clone()));
    window.set_reader_strip_pages(ModelRc::from(strip_model.clone()));
    window.set_reader_dpi_scale(initial_dpi.clamp(0.5, 4.0));
    window.set_library_card_density(settings.card_density.to_index());
    window.set_library_cover_fit(settings.cover_fit.to_index());
    window.set_sort_order(settings.default_sort_order.to_index());
    {
        let tokens = window.global::<Tokens>();
        tokens.set_font_family(settings.ui_font_family.clone().into());
        tokens.set_font_scale(settings.ui_font_scale.factor());
    }

    let initial_sort = settings.default_sort_order;
    let initial_sort_dir = if settings.default_sort_asc {
        SortDirection::Asc
    } else {
        initial_sort.default_direction()
    };
    window.set_sort_asc(initial_sort_dir.is_asc());

    let sidebar_open = db
        .load_kv_setting("sidebar_open")
        .ok()
        .flatten()
        .is_none_or(|v| v != "0");
    window.set_sidebar_open(sidebar_open);

    // Restore persisted window geometry (#8) safely when running on a real desktop window.
    if let Ok(Some(geom)) = db.load_window_geometry() {
        if geom.maximized {
            window.window().set_maximized(true);
        } else {
            window.window().set_size(PhysicalSize::new(
                geom.width.clamp(960, 7680),
                geom.height.clamp(620, 4320),
            ));
            if geom.x >= -100 && geom.y >= -40 && geom.x < 6000 && geom.y < 3600 {
                window
                    .window()
                    .set_position(PhysicalPosition::new(geom.x, geom.y));
            }
        }
    }

    let auto_scan = settings.auto_scan_on_startup;
    let controller = Rc::new(RefCell::new(AppController {
        win: window.as_weak(),
        data_dir,
        data_dir_source,
        pending_data_dir_target: None,
        is_migrating_data_dir: false,
        data_dir_status_text: String::new(),
        db_path,
        thumbs_dir,
        db,
        settings,
        installed_fonts: Vec::new(),
        translation_dict,
        search_text: String::new(),
        scope: LibraryScope::All,
        sort: initial_sort,
        sort_dir: initial_sort_dir,
        autocomplete_tokens: Vec::new(),
        selection_mode: false,
        selected_ids: HashSet::new(),
        last_selected_book_id: None,
        pending_drop_paths: Vec::new(),
        drop_debounce_timer: slint::Timer::default(),
        folder_watcher: None,
        lan_server: None,
        last_grid_width: 1120,
        is_scanning: false,
        scan_cancel: None,
        offline_match_cancel: None,
        offline_index_cancel: None,
        thumb_stats_in_flight: false,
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
        pending_candidates_book_id: None,
        pending_candidates_source: CandidateSearchSource::Nhentai,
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
        progress_save_timer: slint::Timer::default(),
        slideshow_timer: slint::Timer::default(),
        idle_trim_timer: slint::Timer::default(),
        caches_trimmed_for_idle: false,
    }));

    CONTROLLER.with(|slot| {
        *slot.borrow_mut() = Some(controller);
    });

    bindings::bind_callbacks(window);
    if window.window().has_winit_window() {
        window
            .window()
            .on_winit_window_event(|_win, event| match event {
                winit::event::WindowEvent::DroppedFile(path) => {
                    let dropped = path.clone();
                    let _ = slint::invoke_from_event_loop(move || {
                        with_user_controller(|ctrl| ctrl.queue_dropped_path(dropped));
                    });
                    EventResult::PreventDefault
                }
                winit::event::WindowEvent::MouseInput {
                    state: winit::event::ElementState::Pressed,
                    button: winit::event::MouseButton::Back,
                    ..
                } => {
                    let _ = slint::invoke_from_event_loop(|| {
                        with_user_controller(|ctrl| ctrl.handle_mouse_back_button());
                    });
                    EventResult::PreventDefault
                }
                _ => EventResult::Propagate,
            });
    }
    with_controller(|ctrl| {
        ctrl.apply_grid_layout(ctrl.last_grid_width);
        ctrl.refresh_sidebar();
        ctrl.refresh_library();
        ctrl.sync_settings_to_ui(false);
        ctrl.sync_folder_watcher();
        ctrl.sync_lan_server();
        ctrl.restore_last_batch_status();
        ctrl.touch_user_activity();
        if auto_scan
            && ctrl
                .db
                .list_library_roots()
                .map(|r| !r.is_empty())
                .unwrap_or(false)
        {
            ctrl.startup_scan_timer.start(
                slint::TimerMode::SingleShot,
                Duration::from_millis(350),
                || {
                    with_controller(|c| c.start_background_scan());
                },
            );
        }
    });

    Ok(())
}

impl AppController {
    pub(super) fn show_toast(&self, msg: &str) {
        let Some(win) = self.win.upgrade() else {
            return;
        };
        win.set_toast_message(msg.into());
        let win_weak = self.win.clone();
        self.toast_timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(6),
            move || {
                if let Some(w) = win_weak.upgrade() {
                    w.set_toast_message(slint::SharedString::new());
                }
            },
        );
    }

    pub(super) fn online_cfg(&self) -> OnlineFetchConfig {
        OnlineFetchConfig::from_settings_with_interval(
            &self.settings.nhentai_api_key,
            self.settings.proxy_mode,
            &self.settings.proxy_url,
            self.settings.batch_interval_preset,
        )
        .with_saucenao_api_key(&self.settings.saucenao_api_key)
    }

    pub(super) fn window_scale_factor(&self) -> f32 {
        self.win
            .upgrade()
            .map(|w| w.window().scale_factor())
            .unwrap_or(1.0)
    }

    pub(super) fn batch_log_path(&self) -> PathBuf {
        self.db_path
            .parent()
            .map(|p| p.join("batch_match.log"))
            .unwrap_or_else(|| PathBuf::from("batch_match.log"))
    }

    pub(super) fn offline_sidecar_path(&self) -> PathBuf {
        default_sidecar_path(&self.data_dir)
    }

    pub(super) fn has_valid_offline_db(&self) -> bool {
        let p = self.settings.offline_db_path.trim();
        !p.is_empty() && std::path::Path::new(p).is_file()
    }

    /// Rearm the single-shot idle trim timer on user interaction (0 Hz once trimmed).
    pub(super) fn touch_user_activity(&mut self) {
        self.caches_trimmed_for_idle = false;
        self.idle_trim_timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_secs(IDLE_CACHE_TRIM_SECS),
            || {
                with_controller(|ctrl| ctrl.trim_caches_if_idle());
            },
        );
    }

    /// Release rebuildable caches when minimized or idle without active background jobs.
    pub(super) fn trim_caches_if_idle(&mut self) {
        if self.caches_trimmed_for_idle {
            return;
        }
        let active_job = self.is_scanning
            || self.batch_cancel.is_some()
            || self.thumb_rebuild_cancel.is_some()
            || self.offline_match_cancel.is_some()
            || self.offline_index_cancel.is_some();
        if active_job {
            self.touch_user_activity();
            return;
        }

        let is_minimized = self
            .win
            .upgrade()
            .is_some_and(|w| w.window().is_minimized());
        let active_view = self.win.upgrade().map(|w| w.get_active_view()).unwrap_or(0);

        // Release cover thumbnail cache whenever minimized or sitting idle outside Library view.
        if is_minimized || active_view != 0 {
            self.thumb_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
        }
        // Release Detail archive handle & thumbs when minimized or outside Detail view.
        if is_minimized || active_view != 1 {
            self.detail_thumb_model.clear();
            let _ = self.detail_thumb_tx.try_send(DetailThumbRequest::CloseBook);
        }
        // Flush any pending reader progress when idle so no progress is lost.
        self.flush_reader_progress();
        if is_minimized && self.reader.active_book_id.is_none() {
            self.page_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner())
                .clear();
        }
        win_platform::trim_process_memory();
        self.caches_trimmed_for_idle = true;
    }

    /// Signal cooperative cancellation to all background tasks, flush reader progress,
    /// persist window geometry, and release archive handles before the window closes.
    pub(super) fn shutdown_gracefully(&mut self) {
        self.toast_timer.stop();
        self.search_debounce_timer.stop();
        self.drop_debounce_timer.stop();
        self.startup_scan_timer.stop();
        self.reader_rerender_timer.stop();
        self.strip_scroll_timer.stop();
        self.progress_save_timer.stop();
        self.stop_reader_slideshow();
        self.idle_trim_timer.stop();

        if let Some(mut watcher) = self.folder_watcher.take() {
            watcher.stop();
        }
        if let Some(mut server) = self.lan_server.take() {
            server.stop();
        }

        if let Some(win) = self.win.upgrade() {
            let w = win.window();
            if !w.is_minimized() {
                let pos = w.position();
                let size = w.size();
                if size.width >= 960 && size.height >= 620 {
                    let geom = WindowGeometry {
                        x: pos.x,
                        y: pos.y,
                        width: size.width,
                        height: size.height,
                        maximized: w.is_maximized(),
                    };
                    let _ = self.db.save_window_geometry(&geom);
                }
            }
        }

        if let Some(cancel) = &self.scan_cancel {
            cancel.store(true, Ordering::Release);
        }
        if let Some(cancel) = &self.batch_cancel {
            cancel.store(true, Ordering::Release);
        }
        if let Some(cancel) = &self.thumb_rebuild_cancel {
            cancel.store(true, Ordering::Release);
        }
        if let Some(cancel) = &self.offline_match_cancel {
            cancel.store(true, Ordering::Release);
        }
        if let Some(cancel) = &self.offline_index_cancel {
            cancel.store(true, Ordering::Release);
        }

        self.flush_reader_progress();
        self.reader_gen.advance();
        let _ = self.reader_tx.try_send(ReaderCommand::CloseBook);
        let _ = self.detail_thumb_tx.try_send(DetailThumbRequest::CloseBook);

        self.detail_thumb_model.clear();
        self.thumb_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.page_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }
}

#[cfg(test)]
mod tests {
    use super::resolve_detail_search_inputs;
    use doujinvault_core::model::{BookDetail, BookFormat, MetadataStatus, Tag, TagNamespace};

    #[test]
    fn resolve_detail_search_inputs_preserves_raw_filename_volume_and_jp_title_for_tier2_books() {
        let detail = BookDetail {
            id: 2187,
            file_path: r"H:\adult_manga\[乱視と君と。 (santa)] 彼女催眠 1 (C100) [satoritokoishi汉化] [个人重嵌] v2.cbz".to_string(),
            file_format: BookFormat::Cbz,
            file_size: 40_000_000,
            raw_filename: "[乱視と君と。 (santa)] 彼女催眠 1 (C100) [satoritokoishi汉化] [个人重嵌] v2.cbz".to_string(),
            title: "Kanojo Saimin".to_string(),
            title_jp: String::new(),
            page_count: 48,
            cover_page_index: 0,
            cover_sha1: "a".repeat(40),
            thumb_rel_path: String::new(),
            language_badge: "中".to_string(),
            rating: 0,
            last_read_page: 0,
            last_read_at: None,
            metadata_status: MetadataStatus::Tier2,
            source_url: "https://nhentai.net/g/679121/".to_string(),
            nh_not_found: false,
            imported_at: 0,
            tags: vec![
                Tag {
                    id: 1,
                    namespace: TagNamespace::Artist,
                    name: "santa".to_string(),
                    name_zh: String::new(),
                    book_count: 1,
                },
                Tag {
                    id: 2,
                    namespace: TagNamespace::Language,
                    name: "chinese".to_string(),
                    name_zh: "中文".to_string(),
                    book_count: 1,
                },
            ],
            collection_ids: Vec::new(),
        };

        let inputs = resolve_detail_search_inputs(&detail);
        assert_eq!(inputs.primary_title, "彼女催眠 1");
        assert!(inputs.extra_titles.iter().any(|t| t == "Kanojo Saimin"));
        assert!(inputs.artists.iter().any(|a| a == "santa"));
        assert!(inputs.artists.iter().any(|a| a == "乱視と君と。"));
        assert_eq!(inputs.lang_badge, "中");
    }
}
