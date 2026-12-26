//! Slint `MainWindow` callback bindings grouped by view, plus window lifecycle teardown.

use super::{with_controller, with_user_controller};
use crate::MainWindow;
use crate::ui_helpers::mode_from_int;
use crate::win_platform;
use doujinvault_core::metadata::batch_matcher::BatchMode;
use doujinvault_core::model::{LibraryScope, TaxonomyCategory, TaxonomySort};
use doujinvault_core::reader_nav::ScrollAnchor;
use doujinvault_core::scanner::batch_rename_zip_to_cbz;
use slint::{CloseRequestResponse, ComponentHandle};

pub(super) fn bind_callbacks(window: &MainWindow) {
    bind_library_callbacks(window);
    bind_taxonomy_callbacks(window);
    bind_detail_callbacks(window);
    bind_reader_callbacks(window);
    bind_settings_callbacks(window);
    bind_window_lifecycle(window);
}

fn bind_window_lifecycle(window: &MainWindow) {
    window.window().on_close_requested(|| {
        with_controller(|ctrl| ctrl.shutdown_gracefully());
        CloseRequestResponse::HideWindow
    });
}

fn bind_library_callbacks(window: &MainWindow) {
    window.on_search_edited(|text| {
        with_user_controller(|ctrl| ctrl.on_search_edited(&text));
    });
    window.on_search_submitted(|text| {
        with_user_controller(|ctrl| {
            ctrl.search_text = text.to_string();
            ctrl.refresh_library();
        });
    });
    window.on_autocomplete_selected(|token| {
        with_user_controller(|ctrl| ctrl.apply_autocomplete_token(&token));
    });
    window.on_set_sort_order(|idx| {
        with_user_controller(|ctrl| ctrl.set_sort_order(idx));
    });
    window.on_reset_to_home(|| {
        with_user_controller(|ctrl| ctrl.reset_to_home());
    });
    window.on_set_scope(|scope_kind, col_id| {
        with_user_controller(|ctrl| ctrl.set_scope(scope_kind, col_id as i64));
    });
    window.on_open_taxonomy(|cat_idx| {
        with_user_controller(|ctrl| ctrl.open_taxonomy(TaxonomyCategory::from_index(cat_idx)));
    });
    window.on_open_random_book(|| {
        with_user_controller(|ctrl| {
            if let Ok(Some(id)) = ctrl.db.get_random_book_id() {
                ctrl.open_book_detail(id);
            } else {
                ctrl.show_toast("書庫內尚無本子可隨機推薦");
            }
        });
    });
    window.on_trigger_scan(|| {
        with_user_controller(|ctrl| ctrl.start_background_scan());
    });
    window.on_toggle_batch_match(|| {
        with_user_controller(|ctrl| ctrl.toggle_batch_smart_match());
    });
    window.on_batch_match_not_found(|| {
        with_user_controller(|ctrl| ctrl.start_not_found_batch_job(BatchMode::EHentaiOnly));
    });
    window.on_retry_smart_match_not_found(|| {
        with_user_controller(|ctrl| ctrl.start_not_found_batch_job(BatchMode::SmartMultiSource));
    });
    window.on_dismiss_batch_status(|| {
        with_user_controller(|ctrl| ctrl.dismiss_batch_status());
    });
    window.on_open_batch_log(|| {
        with_user_controller(|ctrl| ctrl.open_batch_log());
    });
    window.on_copy_batch_status(|| {
        with_user_controller(|ctrl| ctrl.copy_batch_status());
    });
    window.on_open_book(|id| {
        with_user_controller(|ctrl| ctrl.open_book_detail(id as i64));
    });
    window.on_toggle_favorite(|id| {
        with_user_controller(|ctrl| ctrl.toggle_favorite(id as i64));
    });
    window.on_create_collection(|name| {
        with_user_controller(|ctrl| {
            if let Err(e) = ctrl.db.create_collection(&name) {
                ctrl.show_toast(&format!("建立收藏夾失敗：{e}"));
            } else {
                ctrl.refresh_sidebar();
            }
        });
    });
    window.on_rename_collection(|id, name| {
        with_user_controller(|ctrl| {
            if let Err(e) = ctrl.db.rename_collection(id as i64, &name) {
                ctrl.show_toast(&format!("重新命名失敗：{e}"));
            } else {
                ctrl.refresh_sidebar();
            }
        });
    });
    window.on_delete_collection(|id| {
        with_user_controller(|ctrl| {
            let cid = id as i64;
            if let Err(e) = ctrl.db.delete_collection(cid) {
                ctrl.show_toast(&format!("刪除收藏夾失敗：{e}"));
                return;
            }
            if ctrl.scope == LibraryScope::Collection(cid) {
                ctrl.scope = LibraryScope::All;
            }
            ctrl.refresh_sidebar();
            ctrl.refresh_library();
        });
    });
    window.on_quick_tag_clicked(|ns, name| {
        with_user_controller(|ctrl| ctrl.apply_tag_filter(&ns, &name, 0));
    });
    window.on_grid_width_changed(|w| {
        with_user_controller(|ctrl| ctrl.apply_grid_layout(w));
    });
}

fn bind_taxonomy_callbacks(window: &MainWindow) {
    window.on_taxonomy_go_back(|| {
        with_user_controller(|ctrl| {
            if let Some(win) = ctrl.win.upgrade() {
                win.set_active_view(0);
            }
        });
    });
    window.on_taxonomy_select_category(|cat_idx| {
        with_user_controller(|ctrl| {
            ctrl.taxonomy_category = TaxonomyCategory::from_index(cat_idx);
            ctrl.refresh_taxonomy_view();
        });
    });
    window.on_taxonomy_set_sort(|mode| {
        with_user_controller(|ctrl| {
            ctrl.taxonomy_sort = if mode == 1 {
                TaxonomySort::Alpha
            } else {
                TaxonomySort::Popular
            };
            ctrl.refresh_taxonomy_view();
        });
    });
    window.on_taxonomy_filter_changed(|text| {
        with_user_controller(|ctrl| {
            ctrl.taxonomy_filter = text.to_string();
            ctrl.refresh_taxonomy_view();
        });
    });
    window.on_taxonomy_tag_selected(|ns, name| {
        with_user_controller(|ctrl| ctrl.apply_tag_filter(&ns, &name, 0));
    });
}

fn bind_detail_callbacks(window: &MainWindow) {
    window.on_detail_go_back(|| {
        with_user_controller(|ctrl| ctrl.close_detail_to_library());
    });
    window.on_detail_navigate_prev(|| {
        with_user_controller(|ctrl| {
            if let Some(prev_id) = ctrl.detail_prev_book_id {
                ctrl.open_book_detail(prev_id);
            }
        });
    });
    window.on_detail_navigate_next(|| {
        with_user_controller(|ctrl| {
            if let Some(next_id) = ctrl.detail_next_book_id {
                ctrl.open_book_detail(next_id);
            }
        });
    });
    window.on_detail_copy_title(|| {
        with_user_controller(|ctrl| {
            let title = ctrl.detail_title.clone();
            ctrl.copy_text_with_toast(&title, "作品標題");
        });
    });
    window.on_detail_copy_text(|text, label| {
        with_user_controller(|ctrl| ctrl.copy_text_with_toast(&text, &label));
    });
    window.on_detail_copy_all_info(|| {
        with_user_controller(|ctrl| ctrl.copy_detail_all_info());
    });
    window.on_detail_copy_tag_group(|group_label| {
        with_user_controller(|ctrl| ctrl.copy_detail_tag_group(&group_label));
    });
    window.on_detail_open_source_url(|| {
        with_user_controller(|ctrl| {
            if ctrl.detail_source_url.is_empty() {
                return;
            }
            if !win_platform::open_external_url(&ctrl.detail_source_url) {
                ctrl.show_toast("無法開啟來源網址（僅支援 http:// 或 https://）");
            }
        });
    });
    window.on_detail_start_reading(|page| {
        with_user_controller(|ctrl| ctrl.open_reader_at_page(page.max(0) as usize));
    });
    window.on_detail_set_rating(|rating| {
        with_user_controller(|ctrl| ctrl.set_detail_rating(rating.clamp(0, 5) as u8));
    });
    window.on_detail_toggle_collection(|col_id| {
        with_user_controller(|ctrl| ctrl.toggle_detail_collection(col_id as i64));
    });
    window.on_detail_open_folder(|| {
        with_user_controller(|ctrl| {
            if let Some(path) = &ctrl.detail_file_path {
                win_platform::reveal_in_explorer(path);
            }
        });
    });
    window.on_detail_tag_clicked(|ns, name, mode| {
        with_user_controller(|ctrl| ctrl.apply_tag_filter(&ns, &name, mode));
    });
    window.on_detail_import_url(|url| {
        with_user_controller(|ctrl| ctrl.start_online_import(&url));
    });
    window.on_detail_auto_search(|| {
        with_user_controller(|ctrl| ctrl.start_nhentai_smart_search());
    });
    window.on_detail_search_ehentai(|| {
        with_user_controller(|ctrl| ctrl.start_ehentai_search());
    });
    window.on_detail_search_third_party(|| {
        with_user_controller(|ctrl| ctrl.start_custom_sources_search());
    });
    window.on_detail_apply_candidate(|idx| {
        with_user_controller(|ctrl| ctrl.apply_online_candidate(idx as usize));
    });
    window.on_detail_close_candidates(|| {
        with_user_controller(|ctrl| {
            ctrl.pending_candidates.clear();
            ctrl.pending_candidates_book_id = None;
            if let Some(win) = ctrl.win.upgrade() {
                win.set_detail_show_candidates(false);
            }
        });
    });
    window.on_detail_open_manual_editor(|| {
        with_user_controller(|ctrl| ctrl.open_manual_tag_editor());
    });
    window.on_detail_editor_select_namespace(|ns_idx| {
        with_user_controller(|ctrl| ctrl.editor_select_namespace(ns_idx));
    });
    window.on_detail_editor_tag_input_changed(|txt| {
        with_user_controller(|ctrl| ctrl.editor_on_tag_input_changed(&txt));
    });
    window.on_detail_editor_add_tag(|txt| {
        with_user_controller(|ctrl| ctrl.editor_add_tags_from_input(&txt));
    });
    window.on_detail_editor_pick_suggestion(|ns, name| {
        with_user_controller(|ctrl| ctrl.editor_pick_suggestion(&ns, &name));
    });
    window.on_detail_editor_remove_tag(|ns, name| {
        with_user_controller(|ctrl| ctrl.editor_remove_tag(&ns, &name));
    });
    window.on_detail_editor_toggle_batch_mode(|to_batch, batch_txt| {
        with_user_controller(|ctrl| ctrl.editor_toggle_batch_mode(to_batch, &batch_txt));
    });
    window.on_detail_editor_parse_filename(|| {
        with_user_controller(|ctrl| ctrl.editor_parse_from_filename());
    });
    window.on_detail_save_manual_metadata(
        |title, title_jp, source_url, lang_idx, batch_mode, batch_txt| {
            with_user_controller(|ctrl| {
                ctrl.save_manual_metadata(
                    &title,
                    &title_jp,
                    &source_url,
                    lang_idx,
                    batch_mode,
                    &batch_txt,
                );
            });
        },
    );
    window.on_detail_scrolled(|scroll_y, visible_h, grid_top_y| {
        with_user_controller(|ctrl| {
            ctrl.detail_thumb_model
                .update_visible_window(scroll_y, visible_h, grid_top_y);
        });
    });
}

fn bind_reader_callbacks(window: &MainWindow) {
    window.on_reader_viewport_resized(|w, h| {
        with_user_controller(|ctrl| ctrl.on_reader_viewport_resized(w, h));
    });
    window.on_reader_wheel_scrolled(|delta_y, ctrl_held, vp_w, vp_h| {
        with_user_controller(|ctrl| ctrl.on_reader_wheel(delta_y, ctrl_held, vp_w, vp_h));
    });
    window.on_reader_drag_delta(|dx, dy, vp_w, vp_h| {
        with_user_controller(|ctrl| ctrl.on_reader_drag(dx, dy, vp_w, vp_h));
    });
    window.on_reader_edge_clicked(|is_right| {
        with_user_controller(|ctrl| ctrl.on_reader_edge_click(is_right));
    });
    window.on_reader_key_arrow_left(|| {
        with_user_controller(|ctrl| ctrl.on_reader_edge_click(false));
    });
    window.on_reader_key_arrow_right(|| {
        with_user_controller(|ctrl| ctrl.on_reader_edge_click(true));
    });
    window.on_reader_key_next(|| {
        with_user_controller(|ctrl| ctrl.reader_key_flip(true));
    });
    window.on_reader_key_prev(|| {
        with_user_controller(|ctrl| ctrl.reader_key_flip(false));
    });
    window.on_reader_zoom_step(|delta| {
        with_user_controller(|ctrl| ctrl.reader_zoom_by(delta));
    });
    window.on_reader_zoom_reset(|| {
        with_user_controller(|ctrl| ctrl.reader_zoom_reset());
    });
    window.on_reader_set_view_mode(|mode| {
        with_user_controller(|ctrl| ctrl.reader_set_mode(mode_from_int(mode)));
    });
    window.on_reader_cycle_view_mode(|| {
        with_user_controller(|ctrl| ctrl.reader_cycle_mode());
    });
    window.on_reader_toggle_fullscreen(|| {
        with_user_controller(|ctrl| ctrl.reader_toggle_fullscreen());
    });
    window.on_reader_jump_page(|page| {
        with_user_controller(|ctrl| {
            ctrl.reader_jump_to(page.max(0) as usize, ScrollAnchor::Top);
        });
    });
    window.on_reader_strip_scrolled(|scroll_y, list_content_h| {
        with_user_controller(|ctrl| ctrl.on_reader_strip_scrolled(scroll_y, list_content_h));
    });
    window.on_reader_exit(|| {
        with_user_controller(|ctrl| ctrl.exit_reader());
    });
}

fn bind_settings_callbacks(window: &MainWindow) {
    window.on_settings_opened(|| {
        with_user_controller(|ctrl| ctrl.sync_settings_to_ui(true));
    });
    // Modal COM dialogs pump a nested Win32 message loop; always run them OUTSIDE
    // `with_controller` so background `invoke_from_event_loop` completions never hit RefCell borrow failure.
    window.on_settings_add_root(|| {
        let folder = win_platform::pick_folder_dialog("選擇同人本書庫資料夾");
        let Some(folder) = folder else {
            return;
        };
        with_user_controller(|ctrl| {
            let s = folder.to_string_lossy().into_owned();
            if let Err(e) = ctrl.db.add_library_root(&s) {
                ctrl.show_toast(&format!("新增書庫失敗：{e}"));
            } else {
                ctrl.sync_settings_to_ui(false);
                ctrl.show_toast("已新增書庫資料夾，點擊「立即掃描」開始匯入");
            }
        });
    });
    window.on_settings_remove_root(|id| {
        with_user_controller(|ctrl| {
            if let Err(e) = ctrl.db.remove_library_root(id as i64) {
                ctrl.show_toast(&format!("移除書庫失敗：{e}"));
                return;
            }
            ctrl.sync_settings_to_ui(false);
        });
    });
    window.on_settings_request_zip_rename(|| {
        with_user_controller(|ctrl| {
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
        with_user_controller(|ctrl| match batch_rename_zip_to_cbz(&ctrl.db) {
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
        with_user_controller(|ctrl| {
            if !win_platform::open_folder_in_explorer(&ctrl.data_dir) {
                ctrl.show_toast("無法開啟資料目錄");
            }
        });
    });
    window.on_settings_toggle_rebuild_thumbs(|| {
        with_user_controller(|ctrl| ctrl.toggle_rebuild_thumbnails());
    });
    window.on_settings_cleanup_orphan_thumbs(|| {
        with_user_controller(|ctrl| ctrl.cleanup_orphan_thumbs_now());
    });
    window.on_settings_browse_offline_db(|| {
        let file = win_platform::pick_file_dialog(
            "選擇 E-Hentai 離線資料庫 (api_dump.sqlite)",
            "SQLite 資料庫",
            "*.sqlite;*.db",
        );
        let Some(file) = file else {
            return;
        };
        with_user_controller(|ctrl| {
            if let Some(win) = ctrl.win.upgrade() {
                win.set_settings_offline_db(file.to_string_lossy().into_owned().into());
            }
        });
    });
    window.on_settings_run_offline_match(|| {
        with_user_controller(|ctrl| ctrl.start_offline_batch_match());
    });
    window.on_settings_browse_eh_dict(|| {
        let file = win_platform::pick_file_dialog(
            "選擇 EhTagTranslation 字典 (db.text.json)",
            "JSON 字典",
            "*.json",
        );
        let Some(file) = file else {
            return;
        };
        with_user_controller(|ctrl| {
            if let Some(win) = ctrl.win.upgrade() {
                win.set_settings_eh_dict(file.to_string_lossy().into_owned().into());
            }
        });
    });
    window.on_settings_apply_eh_dict(|| {
        with_user_controller(|ctrl| ctrl.apply_eh_translation_now());
    });
    window.on_settings_add_custom_source(|name, url_template, api_key| {
        with_user_controller(|ctrl| {
            match ctrl
                .db
                .add_custom_meta_source(&name, &url_template, &api_key)
            {
                Ok(_) => {
                    ctrl.sync_settings_to_ui(false);
                    if ctrl.detail_book_id.is_some() {
                        ctrl.refresh_detail_source_count();
                    }
                    ctrl.show_toast(&format!("已新增第三方數據來源：{name}"));
                }
                Err(e) => ctrl.show_toast(&format!("新增來源失敗：{e}")),
            }
        });
    });
    window.on_settings_remove_custom_source(|id| {
        with_user_controller(|ctrl| {
            if let Err(e) = ctrl.db.delete_custom_meta_source(id as i64) {
                ctrl.show_toast(&format!("移除來源失敗：{e}"));
                return;
            }
            ctrl.sync_settings_to_ui(false);
            ctrl.refresh_detail_source_count();
        });
    });
    window.on_settings_test_network(|| {
        with_user_controller(|ctrl| ctrl.test_network_from_settings());
    });
    window.on_settings_save(|| {
        with_user_controller(|ctrl| ctrl.save_settings_from_ui());
    });
}
