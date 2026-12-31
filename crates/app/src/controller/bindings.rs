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
        with_user_controller(|ctrl| ctrl.submit_search(&text));
    });
    window.on_autocomplete_selected(|token| {
        with_user_controller(|ctrl| ctrl.apply_autocomplete_token(&token));
    });
    window.on_autocomplete_confirm_index(|idx| {
        with_user_controller(|ctrl| ctrl.confirm_autocomplete_index(idx));
    });
    window.on_set_sort_order(|idx| {
        with_user_controller(|ctrl| ctrl.set_sort_order(idx));
    });
    window.on_toggle_sort_dir(|| {
        with_user_controller(|ctrl| ctrl.toggle_sort_dir());
    });
    window.on_cycle_card_density(|| {
        with_user_controller(|ctrl| ctrl.cycle_card_density());
    });
    window.on_toggle_cover_fit(|| {
        with_user_controller(|ctrl| ctrl.toggle_cover_fit());
    });
    window.on_sidebar_toggled(|open| {
        with_user_controller(|ctrl| ctrl.on_sidebar_toggled(open));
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
        with_user_controller(|ctrl| ctrl.open_scoped_random_book());
    });
    window.on_trigger_scan(|| {
        with_user_controller(|ctrl| ctrl.start_background_scan());
    });
    window.on_onboarding_add_folder(|| {
        let folder = win_platform::pick_folder_dialog("選擇同人本／漫畫書庫資料夾");
        let Some(folder) = folder else {
            return;
        };
        with_user_controller(|ctrl| {
            let s = folder.to_string_lossy().into_owned();
            if let Err(e) = ctrl.db.add_library_root(&s) {
                ctrl.show_toast(&format!("新增書庫失敗：{e}"));
                return;
            }
            ctrl.sync_settings_to_ui(false);
            ctrl.sync_folder_watcher();
            ctrl.start_background_scan();
        });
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
    window.on_batch_match_filtered(|| {
        with_user_controller(|ctrl| ctrl.batch_match_current_filtered());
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
    window.on_read_book(|id, page| {
        with_user_controller(|ctrl| ctrl.read_book_directly(id as i64, page.max(0) as usize));
    });
    window.on_toggle_favorite(|id| {
        with_user_controller(|ctrl| ctrl.toggle_favorite(id as i64));
    });
    window.on_book_add_to_collection(|book_id, col_id| {
        with_user_controller(|ctrl| {
            ctrl.add_single_book_to_collection(book_id as i64, col_id as i64)
        });
    });
    window.on_book_set_rating(|book_id, rating| {
        with_user_controller(|ctrl| {
            ctrl.set_single_book_rating(book_id as i64, rating.clamp(0, 5) as u8)
        });
    });
    window.on_book_copy_title(|book_id| {
        with_user_controller(|ctrl| ctrl.copy_book_title_by_id(book_id as i64));
    });
    window.on_book_smart_match(|book_id| {
        with_user_controller(|ctrl| ctrl.smart_match_single_book(book_id as i64));
    });
    window.on_book_edit_metadata(|book_id| {
        with_user_controller(|ctrl| ctrl.open_book_editor_from_library(book_id as i64));
    });
    window.on_book_open_folder(|book_id| {
        with_user_controller(|ctrl| ctrl.open_book_folder_by_id(book_id as i64));
    });
    window.on_book_remove_record(|book_id| {
        with_user_controller(|ctrl| ctrl.remove_single_book_record(book_id as i64));
    });
    window.on_paste_into_search(|submit| {
        with_user_controller(|ctrl| ctrl.paste_clipboard_into_search(submit));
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
    window.on_save_smart_collection(|name| {
        with_user_controller(|ctrl| ctrl.save_current_as_smart_collection(&name));
    });
    window.on_apply_smart_collection(|query| {
        with_user_controller(|ctrl| ctrl.apply_smart_collection(&query));
    });
    window.on_rename_smart_collection(|id, name| {
        with_user_controller(|ctrl| ctrl.rename_smart_collection(id as i64, &name));
    });
    window.on_delete_smart_collection(|id| {
        with_user_controller(|ctrl| ctrl.delete_smart_collection(id as i64));
    });
    window.on_apply_search_history(|query| {
        with_user_controller(|ctrl| ctrl.apply_search_history(&query));
    });
    window.on_delete_search_history(|query| {
        with_user_controller(|ctrl| ctrl.delete_search_history(&query));
    });
    window.on_clear_search_history(|| {
        with_user_controller(|ctrl| ctrl.clear_search_history());
    });
    window.on_quick_tag_clicked(|ns, name, mode| {
        with_user_controller(|ctrl| ctrl.apply_tag_filter(&ns, &name, mode));
    });
    window.on_toggle_quick_filter(|tok| {
        with_user_controller(|ctrl| ctrl.toggle_quick_filter(&tok));
    });
    window.on_remove_filter_chip(|idx| {
        with_user_controller(|ctrl| ctrl.remove_filter_chip(idx));
    });
    window.on_toggle_filter_chip_negation(|idx| {
        with_user_controller(|ctrl| ctrl.toggle_filter_chip_negation(idx));
    });
    window.on_toggle_selection_mode(|| {
        with_user_controller(|ctrl| ctrl.toggle_selection_mode());
    });
    window.on_toggle_book_select(|book_id, shift| {
        with_user_controller(|ctrl| ctrl.toggle_book_select(book_id as i64, shift));
    });
    window.on_select_all_visible(|| {
        with_user_controller(|ctrl| ctrl.select_all_visible());
    });
    window.on_clear_selection(|| {
        with_user_controller(|ctrl| ctrl.clear_selection());
    });
    window.on_batch_add_collection(|col_id| {
        with_user_controller(|ctrl| ctrl.batch_add_selected_to_collection(col_id as i64));
    });
    window.on_batch_set_rating(|rating| {
        with_user_controller(|ctrl| ctrl.batch_set_selected_rating(rating.clamp(0, 5) as u8));
    });
    window.on_batch_add_tag(|raw| {
        with_user_controller(|ctrl| ctrl.batch_add_tag_to_selected(&raw));
    });
    window.on_batch_match_selected(|| {
        with_user_controller(|ctrl| ctrl.batch_match_selected_books());
    });
    window.on_batch_remove_records(|| {
        with_user_controller(|ctrl| ctrl.batch_remove_selected_records());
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
    window.on_taxonomy_tag_selected(|ns, name, mode| {
        with_user_controller(|ctrl| ctrl.apply_tag_filter(&ns, &name, mode));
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
    window.on_detail_create_and_attach_collection(|name| {
        with_user_controller(|ctrl| ctrl.create_and_attach_detail_collection(&name));
    });
    window.on_detail_set_cover_page(|page_idx| {
        with_user_controller(|ctrl| ctrl.set_detail_cover_page(page_idx.max(0) as usize));
    });
    window.on_detail_copy_page_image(|page_idx| {
        with_user_controller(|ctrl| ctrl.copy_detail_page_image(page_idx.max(0) as usize));
    });
    window.on_detail_save_page_image(|page_idx| {
        let mut prepared = None;
        with_user_controller(|ctrl| {
            prepared = ctrl.prepare_save_detail_page(page_idx.max(0) as usize);
        });
        let Some((book_path, idx, default_name, ext)) = prepared else {
            with_user_controller(|ctrl| ctrl.show_toast("無法讀取該頁面圖片"));
            return;
        };
        let filter_spec = format!("*.{ext};*.jpg;*.png;*.webp");
        let dest =
            win_platform::save_file_dialog("另存頁面圖片", &default_name, "圖片檔案", &filter_spec);
        let Some(dest) = dest else {
            return;
        };
        with_user_controller(|ctrl| {
            ctrl.execute_save_current_page(&book_path, idx, &dest);
        });
    });
    window.on_detail_paste_url(|import_now| {
        with_user_controller(|ctrl| ctrl.paste_clipboard_into_detail_url(import_now));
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
    window.on_detail_search_offline_db(|| {
        with_user_controller(|ctrl| ctrl.start_offline_db_search());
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
    window.on_detail_research_candidates(|query| {
        with_user_controller(|ctrl| ctrl.research_candidates_with_keyword(&query));
    });
    window.on_detail_close_candidates(|| {
        with_user_controller(|ctrl| {
            ctrl.pending_candidates.clear();
            ctrl.pending_candidates_book_id = None;
            if let Some(win) = ctrl.win.upgrade() {
                win.set_detail_show_candidates(false);
                win.set_detail_candidates_expanded(false);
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
    window.on_reader_jump_page_text(|raw| {
        with_user_controller(|ctrl| ctrl.reader_jump_page_text(&raw));
    });
    window.on_reader_strip_scrolled(|scroll_y, list_content_h| {
        with_user_controller(|ctrl| ctrl.on_reader_strip_scrolled(scroll_y, list_content_h));
    });
    window.on_reader_set_rating(|rating| {
        with_user_controller(|ctrl| ctrl.reader_set_rating(rating.clamp(0, 5) as u8));
    });
    window.on_reader_toggle_favorite(|| {
        with_user_controller(|ctrl| ctrl.reader_toggle_favorite());
    });
    window.on_reader_navigate_prev_book(|| {
        with_user_controller(|ctrl| ctrl.reader_navigate_adjacent_book(false));
    });
    window.on_reader_navigate_next_book(|| {
        with_user_controller(|ctrl| ctrl.reader_navigate_adjacent_book(true));
    });
    window.on_reader_toggle_direction(|| {
        with_user_controller(|ctrl| ctrl.reader_toggle_direction());
    });
    window.on_reader_toggle_double_offset(|| {
        with_user_controller(|ctrl| ctrl.reader_toggle_double_offset());
    });
    window.on_reader_toggle_single_cover(|| {
        with_user_controller(|ctrl| ctrl.reader_toggle_single_cover());
    });
    window.on_reader_cycle_strip_width(|| {
        with_user_controller(|ctrl| ctrl.reader_cycle_strip_width());
    });
    window.on_reader_toggle_corner_page(|| {
        with_user_controller(|ctrl| ctrl.reader_toggle_corner_page());
    });
    window.on_reader_toggle_slideshow(|| {
        with_user_controller(|ctrl| ctrl.reader_toggle_slideshow());
    });
    window.on_reader_set_slideshow_secs(|secs| {
        with_user_controller(|ctrl| ctrl.reader_set_slideshow_secs(secs.clamp(2, 60) as u32));
    });
    window.on_reader_save_current_page(|| {
        let mut prepared = None;
        with_user_controller(|ctrl| {
            prepared = ctrl.prepare_save_current_page();
        });
        let Some((book_path, page_idx, default_name, ext)) = prepared else {
            with_user_controller(|ctrl| ctrl.show_toast("無法讀取目前頁面圖片"));
            return;
        };
        let filter_spec = format!("*.{ext};*.jpg;*.png;*.webp");
        let dest = win_platform::save_file_dialog(
            "另存目前頁面圖片",
            &default_name,
            "圖片檔案",
            &filter_spec,
        );
        let Some(dest) = dest else {
            return;
        };
        with_user_controller(|ctrl| {
            ctrl.execute_save_current_page(&book_path, page_idx, &dest);
        });
    });
    window.on_reader_copy_current_page(|| {
        with_user_controller(|ctrl| ctrl.reader_copy_current_page_image());
    });
    window.on_reader_toggle_bookmark(|| {
        with_user_controller(|ctrl| ctrl.reader_toggle_bookmark());
    });
    window.on_reader_remove_bookmark(|page| {
        with_user_controller(|ctrl| ctrl.reader_remove_bookmark(page.max(0) as u32));
    });
    window.on_reader_toggle_drawer(|| {
        with_user_controller(|ctrl| ctrl.reader_toggle_drawer());
    });
    window.on_reader_drawer_scrolled(|sy, vh| {
        with_user_controller(|ctrl| ctrl.on_reader_drawer_scrolled(sy, vh));
    });
    window.on_reader_exit(|| {
        with_user_controller(|ctrl| ctrl.exit_reader());
    });
}

fn bind_settings_callbacks(window: &MainWindow) {
    window.on_settings_opened(|| {
        with_user_controller(|ctrl| ctrl.sync_settings_to_ui(true));
    });
    window.on_settings_request_close(|| {
        with_user_controller(|ctrl| ctrl.request_close_settings());
    });
    window.on_settings_discard_and_close(|| {
        with_user_controller(|ctrl| ctrl.discard_and_close_settings());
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
                ctrl.sync_folder_watcher();
                ctrl.show_toast("已新增書庫資料夾，正在自動掃描...");
                ctrl.start_background_scan();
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
            ctrl.sync_folder_watcher();
        });
    });
    window.on_settings_open_duplicates(|| {
        with_user_controller(|ctrl| ctrl.open_duplicates_dialog());
    });
    window.on_duplicates_refresh(|| {
        with_user_controller(|ctrl| ctrl.refresh_duplicates_dialog());
    });
    window.on_duplicates_remove_record(|id| {
        with_user_controller(|ctrl| ctrl.remove_duplicate_book_record(id as i64));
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
    window.on_settings_choose_data_dir(|| {
        let mut allowed = false;
        with_user_controller(|ctrl| {
            allowed = ctrl.can_choose_data_dir();
        });
        if !allowed {
            return;
        }
        let Some(folder) = win_platform::pick_folder_dialog("選擇 DoujinVault 資料目錄")
        else {
            return;
        };
        with_user_controller(|ctrl| ctrl.stage_data_dir_change(folder));
    });
    window.on_settings_reset_data_dir(|| {
        with_user_controller(|ctrl| ctrl.stage_reset_data_dir());
    });
    window.on_settings_confirm_data_dir_change(|copy_existing| {
        with_user_controller(|ctrl| ctrl.confirm_data_dir_change(copy_existing));
    });
    window.on_settings_cancel_data_dir_change(|| {
        with_user_controller(|ctrl| ctrl.cancel_data_dir_change());
    });
    window.on_settings_open_data_dir(|| {
        with_user_controller(|ctrl| {
            if !win_platform::open_folder_in_explorer(&ctrl.data_dir) {
                ctrl.show_toast("無法開啟資料目錄");
            }
        });
    });
    window.on_settings_font_search_changed(|query| {
        with_user_controller(|ctrl| ctrl.filter_settings_fonts(&query));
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
                ctrl.sync_offline_db_status_to_ui(&win);
            }
        });
    });
    window.on_settings_toggle_build_offline_index(|| {
        with_user_controller(|ctrl| ctrl.toggle_build_offline_index());
    });
    window.on_settings_run_offline_match(|| {
        with_user_controller(|ctrl| ctrl.toggle_offline_batch_match());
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
    window.on_settings_generate_lan_token(|| {
        with_user_controller(|ctrl| ctrl.generate_lan_token_in_ui());
    });
    window.on_settings_copy_lan_text(|text, label| {
        with_user_controller(|ctrl| {
            if text.trim().is_empty() {
                ctrl.show_toast(&format!("{label}目前為空"));
            } else {
                ctrl.copy_text_with_toast(&text, &label);
            }
        });
    });
    window.on_settings_open_lan_web_url(|| {
        with_user_controller(|ctrl| ctrl.open_lan_web_url());
    });
    window.on_settings_save(|| {
        with_user_controller(|ctrl| ctrl.save_settings_from_ui());
    });
}
