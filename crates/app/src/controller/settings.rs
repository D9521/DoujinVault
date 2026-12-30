//! Settings overlay synchronization, dirty-checked persistence, async thumb cache stats,
//! thumbnail rebuild, network diagnostics, and offline DB matching.

use super::{AppController, PROGRESS_THROTTLE_MS, format_panic_payload, with_controller};
use crate::system_fonts::{enumerate_installed_fonts, filter_installed_fonts};
use crate::ui_helpers::{format_bytes, mode_from_int, mode_to_int};
use crate::win_platform;
use crate::workers::ReaderCommand;
use crate::{CustomSourceItem, FontFamilyItem, LibraryRootItem, MainWindow, Tokens};
use doujinvault_core::db::Database;
use doujinvault_core::metadata::eh_translation::load_eh_translation_file;
use doujinvault_core::metadata::offline_db::run_offline_batch_match;
use doujinvault_core::metadata::online_fetcher::{OnlineFetchConfig, test_network_connectivity};
use doujinvault_core::metadata::proxy::{describe_system_proxy, validate_proxy_settings};
use doujinvault_core::model::{
    AppSettings, BatchIntervalPreset, CardDensity, CoverFit, EdgeSensitivity, ProxyMode,
    ReaderResizeFilter, ReaderSharpenLevel, ReadingDirection, RendererBackend, SortOrder,
    ThumbQualityPreset, TitleDisplayMode, UiFontScale,
};
use doujinvault_core::scanner::{
    RebuildThumbsProgress, cleanup_orphan_thumbnails, compute_thumb_cache_stats, rebuild_thumbnails,
};
use doujinvault_server::{LanServerHandle, ServerConfig, generate_access_token};
use slint::{ComponentHandle, ModelRc, VecModel};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

impl AppController {
    pub(super) fn sync_settings_to_ui(&mut self, refresh_stats_async: bool) {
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
        win.set_settings_watch_library_folders(self.settings.watch_library_folders);
        self.sync_data_dir_ui(&win);
        win.set_has_batch_log(self.batch_log_path().is_file());

        win.set_settings_card_density(self.settings.card_density.to_index());
        win.set_settings_cover_fit(self.settings.cover_fit.to_index());
        win.set_settings_default_sort_order(self.settings.default_sort_order.to_index());
        win.set_settings_title_display_mode(self.settings.title_display_mode.to_index());
        win.set_settings_ui_font_family(self.settings.ui_font_family.clone().into());
        win.set_settings_ui_font_scale(self.settings.ui_font_scale.to_index());
        if refresh_stats_async {
            win.set_settings_font_search_query(slint::SharedString::new());
            self.ensure_installed_fonts_loaded();
        }
        let font_query = win.get_settings_font_search_query().to_string();
        self.apply_font_search_filter(&win, &font_query);
        win.set_settings_thumb_quality(self.settings.thumb_quality.to_index());

        win.set_settings_nh_api_key(self.settings.nhentai_api_key.clone().into());
        win.set_settings_saucenao_api_key(self.settings.saucenao_api_key.clone().into());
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
        win.set_settings_reader_slideshow_secs(self.settings.clamped_slideshow_secs() as i32);
        win.set_settings_cache_mb(self.settings.page_cache_mb as i32);
        win.set_settings_preload_pages(self.settings.preload_pages.clamp(1, 4) as i32);
        win.set_settings_reader_resize_filter(self.settings.reader_resize_filter.to_index());
        win.set_settings_reader_upscale_small_pages(self.settings.reader_upscale_small_pages);
        win.set_settings_reader_sharpen(self.settings.reader_sharpen.to_index());
        win.set_settings_renderer_backend(self.settings.renderer_backend.to_index());

        win.set_settings_lan_server_enabled(self.settings.lan_server_enabled);
        win.set_settings_lan_server_bind_lan(self.settings.lan_server_bind_lan);
        win.set_settings_lan_server_port(self.settings.clamped_lan_port().to_string().into());
        win.set_settings_lan_server_token(self.settings.lan_server_token.clone().into());
        self.sync_lan_status_to_ui(&win);
        self.sync_metadata_health_to_ui(&win);

        if refresh_stats_async {
            self.refresh_thumb_cache_stats_async();
        }
    }

    fn ensure_installed_fonts_loaded(&mut self) {
        if self.installed_fonts.is_empty() {
            self.installed_fonts = enumerate_installed_fonts();
        }
    }

    fn apply_font_search_filter(&self, win: &MainWindow, query: &str) {
        let items: Vec<FontFamilyItem> = filter_installed_fonts(&self.installed_fonts, query)
            .into_iter()
            .map(|f| FontFamilyItem {
                family: f.family.clone().into(),
                localized_name: f.localized_name.clone().into(),
            })
            .collect();
        win.set_settings_total_font_count(self.installed_fonts.len() as i32);
        win.set_settings_font_list(ModelRc::new(VecModel::from(items)));
    }

    pub(super) fn filter_settings_fonts(&mut self, query: &str) {
        self.ensure_installed_fonts_loaded();
        let Some(win) = self.win.upgrade() else {
            return;
        };
        self.apply_font_search_filter(&win, query);
    }

    /// Compute thumbnail directory stats on a background thread so UI never blocks on I/O.
    pub(super) fn refresh_thumb_cache_stats_async(&mut self) {
        if self.thumb_stats_in_flight {
            return;
        }
        let referenced = self
            .db
            .list_referenced_thumb_rel_paths()
            .unwrap_or_default();
        let thumbs_dir = self.thumbs_dir.clone();
        self.thumb_stats_in_flight = true;

        let spawn_res = std::thread::Builder::new()
            .name("dv-thumb-stats".to_string())
            .spawn(move || {
                let stats = compute_thumb_cache_stats(&thumbs_dir, &referenced);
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
                let _ = slint::invoke_from_event_loop(move || {
                    with_controller(|ctrl| {
                        ctrl.thumb_stats_in_flight = false;
                        if let Some(win) = ctrl.win.upgrade() {
                            win.set_settings_thumb_cache_stats(text.into());
                        }
                    });
                });
            });
        if spawn_res.is_err() {
            self.thumb_stats_in_flight = false;
        }
    }

    pub(super) fn cleanup_orphan_thumbs_now(&mut self) {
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
                self.refresh_thumb_cache_stats_async();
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

    pub(super) fn toggle_rebuild_thumbnails(&mut self) {
        if let Some(cancel) = &self.thumb_rebuild_cancel {
            if !cancel.swap(true, Ordering::AcqRel) {
                self.show_toast("正在停止縮圖重建...");
                if let Some(win) = self.win.upgrade() {
                    win.set_settings_thumb_rebuild_status("正在停止縮圖重建...".into());
                }
            }
            return;
        }

        if let Some(win) = self.win.upgrade() {
            let chosen_preset = ThumbQualityPreset::from_index(win.get_settings_thumb_quality());
            if self.settings.thumb_quality != chosen_preset {
                self.settings.thumb_quality = chosen_preset;
                if let Err(err) = self.db.save_settings(&self.settings) {
                    self.show_toast(&format!("儲存縮圖品質設定失敗：{err}"));
                }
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
                    let relay = std::thread::spawn(move || {
                        let min_gap = Duration::from_millis(PROGRESS_THROTTLE_MS);
                        let mut last_push: Option<Instant> = None;
                        for p in prog_rx {
                            let is_final = p.processed >= p.total;
                            if !is_final && last_push.is_some_and(|t| t.elapsed() < min_gap) {
                                continue;
                            }
                            last_push = Some(Instant::now());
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
                    let _ = relay.join();
                    res
                }));

                let _ = slint::invoke_from_event_loop(move || {
                    with_controller(|ctrl| ctrl.finish_rebuild_thumbnails(preset, outcome));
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

    fn finish_rebuild_thumbnails(
        &mut self,
        preset: ThumbQualityPreset,
        outcome: std::thread::Result<
            Result<
                doujinvault_core::scanner::RebuildThumbsReport,
                doujinvault_core::error::CoreError,
            >,
        >,
    ) {
        self.thumb_rebuild_cancel = None;
        if let Some(win) = self.win.upgrade() {
            win.set_settings_is_rebuilding_thumbs(false);
        }
        let msg = match outcome {
            Ok(Ok(rep)) => {
                let state = if rep.cancelled { "已停止" } else { "完成" };
                self.grid_model.invalidate_thumbs();
                self.refresh_thumb_cache_stats_async();
                format!(
                    "縮圖重建{state}（{}px / Q{}）：成功 {}/{}，失敗 {}",
                    preset.width(),
                    preset.webp_quality() as u32,
                    rep.rebuilt,
                    rep.total,
                    rep.failed
                )
            }
            Ok(Err(e)) => format!("重建縮圖失敗：{e}"),
            Err(payload) => format!(
                "縮圖重建發生非預期異常（已寫入 crash.log）：{}",
                format_panic_payload(payload.as_ref())
            ),
        };
        if let Some(win) = self.win.upgrade() {
            win.set_settings_thumb_rebuild_status(msg.clone().into());
        }
        self.show_toast(&msg);
    }

    pub(super) fn test_network_from_settings(&mut self) {
        let Some(win) = self.win.upgrade() else {
            return;
        };
        if win.get_settings_is_testing_net() {
            return;
        }
        let proxy_mode = ProxyMode::from_index(win.get_settings_proxy_mode());
        let proxy_url = win.get_settings_proxy().to_string();
        let api_key = win.get_settings_nh_api_key().to_string();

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
                        let Some(w) = ctrl.win.upgrade() else {
                            return;
                        };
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
                    });
                });
            });

        if let Err(e) = spawn_res {
            win.set_settings_is_testing_net(false);
            win.set_settings_net_test_ok(false);
            win.set_settings_net_test_status(format!("無法啟動連線測試執行緒：{e}").into());
        }
    }

    fn read_settings_from_ui(
        &self,
        win: &MainWindow,
        proxy_mode: ProxyMode,
        proxy_url: String,
    ) -> AppSettings {
        AppSettings {
            auto_scan_on_startup: win.get_settings_auto_scan_on_startup(),
            watch_library_folders: win.get_settings_watch_library_folders(),
            card_density: CardDensity::from_index(win.get_settings_card_density()),
            cover_fit: CoverFit::from_index(win.get_settings_cover_fit()),
            default_sort_order: SortOrder::from_index(win.get_settings_default_sort_order()),
            default_sort_asc: self.settings.default_sort_asc,
            title_display_mode: TitleDisplayMode::from_index(win.get_settings_title_display_mode()),
            thumb_quality: ThumbQualityPreset::from_index(win.get_settings_thumb_quality()),
            ui_font_family: win.get_settings_ui_font_family().trim().to_string(),
            ui_font_scale: UiFontScale::from_index(win.get_settings_ui_font_scale()),
            nhentai_api_key: win.get_settings_nh_api_key().trim().to_string(),
            saucenao_api_key: win.get_settings_saucenao_api_key().trim().to_string(),
            offline_db_path: win.get_settings_offline_db().trim().to_string(),
            eh_translation_path: win.get_settings_eh_dict().trim().to_string(),
            proxy_mode,
            proxy_url,
            batch_interval_preset: BatchIntervalPreset::from_index(
                win.get_settings_batch_interval_preset(),
            ),
            auto_fallback_ehentai: win.get_settings_auto_fallback_ehentai(),
            default_view_mode: mode_from_int(win.get_settings_view_mode()),
            reading_direction: if win.get_settings_direction() == 1 {
                ReadingDirection::Ltr
            } else {
                ReadingDirection::Rtl
            },
            edge_sensitivity: EdgeSensitivity::from_index(win.get_settings_sensitivity()),
            double_page_single_cover: win.get_settings_double_page_single_cover(),
            page_cache_mb: win.get_settings_cache_mb().clamp(128, 1024) as u32,
            preload_pages: win.get_settings_preload_pages().clamp(1, 4) as u8,
            reader_resize_filter: ReaderResizeFilter::from_index(
                win.get_settings_reader_resize_filter(),
            ),
            reader_upscale_small_pages: win.get_settings_reader_upscale_small_pages(),
            reader_sharpen: ReaderSharpenLevel::from_index(win.get_settings_reader_sharpen()),
            renderer_backend: RendererBackend::from_index(win.get_settings_renderer_backend()),
            reader_show_corner_page: self.settings.reader_show_corner_page,
            reader_strip_width_px: self.settings.reader_strip_width_px,
            reader_slideshow_secs: win.get_settings_reader_slideshow_secs().clamp(2, 60) as u32,
            lan_server_enabled: win.get_settings_lan_server_enabled(),
            lan_server_port: win
                .get_settings_lan_server_port()
                .trim()
                .parse::<u16>()
                .ok()
                .filter(|&p| p >= 1024)
                .unwrap_or_else(|| self.settings.clamped_lan_port()),
            lan_server_bind_lan: win.get_settings_lan_server_bind_lan(),
            lan_server_token: win.get_settings_lan_server_token().trim().to_string(),
        }
    }

    pub(super) fn request_close_settings(&mut self) {
        if self.is_migrating_data_dir {
            self.show_toast("資料目錄正在複製遷移中，請稍候完成再關閉設定");
            return;
        }
        let Some(win) = self.win.upgrade() else {
            return;
        };
        let proxy_mode = ProxyMode::from_index(win.get_settings_proxy_mode());
        let proxy_url = win.get_settings_proxy().trim().to_string();
        let draft = self.read_settings_from_ui(&win, proxy_mode, proxy_url);
        if draft != self.settings {
            win.set_settings_show_discard_confirm(true);
            return;
        }
        win.set_settings_show_zip_confirm(false);
        win.set_settings_show_discard_confirm(false);
        win.set_show_settings(false);
    }

    pub(super) fn discard_and_close_settings(&mut self) {
        self.sync_settings_to_ui(false);
        if let Some(win) = self.win.upgrade() {
            win.set_settings_show_zip_confirm(false);
            win.set_settings_show_discard_confirm(false);
            win.set_show_settings(false);
        }
    }

    pub(super) fn save_settings_from_ui(&mut self) {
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

        let mut next = self.read_settings_from_ui(&win, proxy_mode, proxy_url);
        if next.lan_server_enabled && next.lan_server_token.len() < 8 {
            next.lan_server_token = generate_access_token();
            win.set_settings_lan_server_token(next.lan_server_token.clone().into());
        }
        if next == self.settings {
            win.set_settings_show_zip_confirm(false);
            win.set_settings_show_discard_confirm(false);
            win.set_show_settings(false);
            self.show_toast("偏好設定未變更");
            return;
        }

        if let Err(e) = self.db.save_settings(&next) {
            self.show_toast(&format!("儲存偏好設定失敗：{e}"));
            return;
        }

        let prev = std::mem::replace(&mut self.settings, next);
        self.apply_saved_settings_live(&win, &prev);

        win.set_settings_show_zip_confirm(false);
        win.set_settings_show_discard_confirm(false);
        win.set_show_settings(false);
        if self.settings.renderer_backend != prev.renderer_backend {
            self.show_toast("偏好設定已儲存（切換渲染引擎後端將於下次重啟程式後生效）");
        } else {
            self.show_toast("偏好設定已儲存並立即生效");
        }
    }

    fn apply_saved_settings_live(&mut self, win: &MainWindow, prev: &AppSettings) {
        win.set_library_card_density(self.settings.card_density.to_index());
        win.set_library_cover_fit(self.settings.cover_fit.to_index());
        {
            let tokens = win.global::<Tokens>();
            tokens.set_font_family(self.settings.ui_font_family.clone().into());
            tokens.set_font_scale(self.settings.ui_font_scale.factor());
        }
        self.grid_model
            .set_title_mode(self.settings.title_display_mode);
        if self.settings.title_display_mode != prev.title_display_mode
            && let Some(book_id) = self.detail_book_id
            && win.get_active_view() == 1
        {
            self.open_book_detail(book_id);
        }
        self.apply_grid_layout(self.last_grid_width);

        if self.settings.default_sort_order != prev.default_sort_order {
            self.sort = self.settings.default_sort_order;
            win.set_sort_order(self.sort.to_index());
            self.refresh_library();
        }
        if self.settings.watch_library_folders != prev.watch_library_folders {
            self.sync_folder_watcher();
        }
        if self.settings.lan_server_enabled != prev.lan_server_enabled
            || self.settings.lan_server_port != prev.lan_server_port
            || self.settings.lan_server_bind_lan != prev.lan_server_bind_lan
            || self.settings.lan_server_token != prev.lan_server_token
        {
            self.sync_lan_server();
        }
        win.set_reader_slideshow_secs(self.settings.clamped_slideshow_secs() as i32);
        self.sync_metadata_health_to_ui(win);

        self.reader
            .navigator
            .set_sensitivity(self.settings.edge_sensitivity);
        let _ = self.reader_tx.send(ReaderCommand::UpdateCacheCap {
            max_bytes: self.settings.clamped_cache_bytes(),
            pinned_page: self.reader.active_book_id.map(|_| self.reader.current_page),
        });

        let render_quality_changed = self.settings.reader_resize_filter
            != prev.reader_resize_filter
            || self.settings.reader_upscale_small_pages != prev.reader_upscale_small_pages
            || self.settings.reader_sharpen != prev.reader_sharpen
            || self.settings.double_page_single_cover != prev.double_page_single_cover;

        if render_quality_changed {
            let new_config = self.current_reader_render_config();
            let mut cache = self.page_cache.lock().unwrap_or_else(|e| e.into_inner());
            if self.reader.active_book_id.is_some() {
                let cur = self.reader.current_page;
                cache.invalidate_mismatched_config(new_config.signature_hash(), &[cur, cur + 1]);
            } else {
                cache.clear();
            }
            drop(cache);
            if self.reader.active_book_id.is_some() {
                self.dispatch_reader_load(None);
            }
        } else if self.reader.active_book_id.is_some() {
            self.project_current_reader_page(false);
        }
    }

    pub(super) fn apply_eh_translation_now(&mut self) {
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
                if let Err(err) = self.db.save_settings(&self.settings) {
                    self.show_toast(&format!("字典已套用但儲存路徑失敗：{err}"));
                } else {
                    self.show_toast(&format!("中文標籤字典已載入，更新了 {updated} 筆標籤翻譯"));
                }
                self.refresh_sidebar();
            }
            Err(e) => self.show_toast(&format!("字典讀取失敗：{e}")),
        }
    }

    pub(super) fn start_offline_batch_match(&mut self) {
        if self.is_offline_matching {
            self.show_toast("離線元數據秒配正在執行中，請稍候");
            return;
        }
        let offline_path = self
            .win
            .upgrade()
            .map(|w| w.get_settings_offline_db().to_string())
            .unwrap_or_else(|| self.settings.offline_db_path.clone());
        if offline_path.trim().is_empty() {
            self.show_toast("請先選擇離線元資料庫 (api_dump.sqlite)");
            return;
        }
        self.is_offline_matching = true;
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
                    with_controller(|ctrl| {
                        ctrl.is_offline_matching = false;
                        match outcome {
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
                        }
                    });
                });
            });

        if let Err(e) = spawn_res {
            self.is_offline_matching = false;
            self.show_toast(&format!("無法啟動離線秒配執行緒：{e}"));
        }
    }

    // ── Optional LAN Web / OPDS Streaming Server (#18) ───────────────────────

    pub(super) fn sync_lan_server(&mut self) {
        if let Some(mut old) = self.lan_server.take() {
            old.stop();
        }

        if !self.settings.lan_server_enabled {
            if let Some(win) = self.win.upgrade() {
                self.sync_lan_status_to_ui(&win);
            }
            return;
        }

        if self.settings.lan_server_token.trim().len() < 8 {
            self.settings.lan_server_token = generate_access_token();
            let _ = self.db.save_settings(&self.settings);
            if let Some(win) = self.win.upgrade() {
                win.set_settings_lan_server_token(self.settings.lan_server_token.clone().into());
            }
        }

        let cfg = ServerConfig {
            db_path: self.db_path.clone(),
            thumbs_dir: self.thumbs_dir.clone(),
            bind_lan: self.settings.lan_server_bind_lan,
            port: self.settings.clamped_lan_port(),
            auth_token: self.settings.lan_server_token.clone(),
        };

        match LanServerHandle::start(cfg) {
            Ok(handle) => {
                self.lan_server = Some(handle);
                if let Some(win) = self.win.upgrade() {
                    self.sync_lan_status_to_ui(&win);
                }
            }
            Err(err) => {
                self.settings.lan_server_enabled = false;
                let _ = self.db.save_settings(&self.settings);
                if let Some(win) = self.win.upgrade() {
                    win.set_settings_lan_server_enabled(false);
                    win.set_settings_lan_server_running(false);
                    win.set_settings_lan_server_web_url(slint::SharedString::new());
                    win.set_settings_lan_server_opds_url(slint::SharedString::new());
                    win.set_settings_lan_server_status_text(format!("啟動失敗：{err}").into());
                }
                self.show_toast(&format!("區網閱讀服務啟動失敗：{err}"));
            }
        }
    }

    fn sync_lan_status_to_ui(&self, win: &MainWindow) {
        if let Some(handle) = &self.lan_server {
            let port = handle.bound_addr().port();
            let host = if self.settings.lan_server_bind_lan {
                win_platform::local_lan_ipv4().unwrap_or_else(|| "127.0.0.1".to_string())
            } else {
                "127.0.0.1".to_string()
            };
            let web_url = format!("http://{host}:{port}/");
            let opds_url = format!("http://{host}:{port}/opds");
            let scope_label = if self.settings.lan_server_bind_lan {
                "區域網路（同 Wi-Fi 裝置可存取）"
            } else {
                "僅限本機連線"
            };
            win.set_settings_lan_server_running(true);
            win.set_settings_lan_server_web_url(web_url.into());
            win.set_settings_lan_server_opds_url(opds_url.into());
            win.set_settings_lan_server_status_text(
                format!("已在通訊埠 {port} 監聽 — {scope_label}").into(),
            );
        } else {
            win.set_settings_lan_server_running(false);
            win.set_settings_lan_server_web_url(slint::SharedString::new());
            win.set_settings_lan_server_opds_url(slint::SharedString::new());
            win.set_settings_lan_server_status_text(
                "尚未啟動（開啟下方開關並點擊「儲存並套用」即可啟用）".into(),
            );
        }
    }

    pub(super) fn generate_lan_token_in_ui(&self) {
        let tok = generate_access_token();
        if let Some(win) = self.win.upgrade() {
            win.set_settings_lan_server_token(tok.into());
        }
        self.show_toast("已產生新的 24 碼隨機存取密碼（請點「儲存並套用」生效）");
    }

    pub(super) fn open_lan_web_url(&self) {
        let Some(win) = self.win.upgrade() else {
            return;
        };
        let url = win.get_settings_lan_server_web_url().to_string();
        if url.is_empty() {
            self.show_toast("區網閱讀服務尚未啟動");
            return;
        }
        if !win_platform::open_external_url(&url) {
            self.show_toast("無法開啟本機瀏覽器");
        }
    }
}
