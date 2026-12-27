//! Multi-select batch actions (#4), context-menu book actions (#3), direct reader launch,
//! drag-and-drop import (#1), and mouse side-button navigation (#13).

use super::{AppController, format_panic_payload, with_controller};
use crate::win_platform;
use doujinvault_core::db::Database;
use doujinvault_core::metadata::editor::parse_tag_entries;
use doujinvault_core::model::TagNamespace;
use doujinvault_core::scanner::scan_dropped_paths;
use std::path::PathBuf;
use std::time::Duration;

impl AppController {
    // ── Multi-Select Mode & Batch Operations (#4) ────────────────────────────

    pub(super) fn toggle_selection_mode(&mut self) {
        self.selection_mode = !self.selection_mode;
        if !self.selection_mode {
            self.selected_ids.clear();
            self.last_selected_book_id = None;
        }
        self.sync_selection_ui();
    }

    pub(super) fn toggle_book_select(&mut self, book_id: i64, shift_held: bool) {
        self.selection_mode = true;
        if shift_held && let Some(anchor) = self.last_selected_book_id {
            for id in self.grid_model.book_ids_in_range(anchor, book_id) {
                self.selected_ids.insert(id);
            }
        } else if !self.selected_ids.remove(&book_id) {
            self.selected_ids.insert(book_id);
        }
        self.last_selected_book_id = Some(book_id);
        self.sync_selection_ui();
    }

    pub(super) fn select_all_visible(&mut self) {
        self.selection_mode = true;
        self.selected_ids = self.grid_model.visible_book_ids().into_iter().collect();
        self.sync_selection_ui();
    }

    pub(super) fn clear_selection(&mut self) {
        self.selection_mode = false;
        self.selected_ids.clear();
        self.last_selected_book_id = None;
        self.sync_selection_ui();
    }

    pub(super) fn sync_selection_ui(&self) {
        self.grid_model.set_selected_ids(&self.selected_ids);
        if let Some(win) = self.win.upgrade() {
            win.set_selection_mode(self.selection_mode);
            win.set_selected_count(self.selected_ids.len() as i32);
        }
    }

    pub(super) fn batch_add_selected_to_collection(&mut self, col_id: i64) {
        let ids: Vec<i64> = self.selected_ids.iter().copied().collect();
        if ids.is_empty() {
            return;
        }
        match self.db.batch_add_books_to_collection(col_id, &ids) {
            Ok(added) => {
                self.refresh_sidebar();
                self.refresh_library();
                self.show_toast(&format!(
                    "已將 {} 本加入收藏夾（新增 {} 筆關聯）",
                    ids.len(),
                    added
                ));
            }
            Err(e) => self.show_toast(&format!("批量加入收藏夾失敗：{e}")),
        }
    }

    pub(super) fn batch_set_selected_rating(&mut self, rating: u8) {
        let ids: Vec<i64> = self.selected_ids.iter().copied().collect();
        if ids.is_empty() {
            return;
        }
        match self.db.batch_set_books_rating(&ids, rating) {
            Ok(_) => {
                for id in &ids {
                    self.grid_model.update_rating(*id, rating);
                }
                let label = if rating == 0 {
                    "已清除所選作品評分".to_string()
                } else {
                    format!("已將 {} 本作品評分為 {rating} ★", ids.len())
                };
                self.show_toast(&label);
            }
            Err(e) => self.show_toast(&format!("批量評分失敗：{e}")),
        }
    }

    pub(super) fn batch_add_tag_to_selected(&mut self, raw_input: &str) {
        let ids: Vec<i64> = self.selected_ids.iter().copied().collect();
        if ids.is_empty() {
            return;
        }
        let tags = parse_tag_entries(
            raw_input,
            TagNamespace::Mixed,
            self.translation_dict.as_deref(),
        );
        if tags.is_empty() {
            self.show_toast("請輸入有效標籤（例如 female:glasses 或 artist:名稱）");
            return;
        }
        match self.db.batch_add_tags_to_books(&ids, &tags) {
            Ok(_) => {
                self.refresh_sidebar();
                self.show_toast(&format!(
                    "已為 {} 本作品套用 {} 個標籤",
                    ids.len(),
                    tags.len()
                ));
            }
            Err(e) => self.show_toast(&format!("批量加入標籤失敗：{e}")),
        }
    }

    pub(super) fn batch_match_selected_books(&mut self) {
        let ids: Vec<i64> = self.selected_ids.iter().copied().collect();
        if ids.is_empty() {
            return;
        }
        self.start_targeted_batch_match(&ids, "所選作品");
    }

    pub(super) fn batch_match_current_filtered(&mut self) {
        let ids = self.grid_model.visible_book_ids();
        if ids.is_empty() {
            self.show_toast("目前列表沒有作品可補全");
            return;
        }
        self.start_targeted_batch_match(&ids, "目前篩選結果");
    }

    pub(super) fn batch_remove_selected_records(&mut self) {
        let ids: Vec<i64> = self.selected_ids.iter().copied().collect();
        if ids.is_empty() {
            return;
        }
        match self.db.delete_books_by_ids(&ids) {
            Ok(removed) => {
                self.clear_selection();
                self.refresh_sidebar();
                self.refresh_library();
                self.show_toast(&format!("已從書庫移除 {removed} 筆紀錄（原檔未受影響）"));
            }
            Err(e) => self.show_toast(&format!("移除書庫紀錄失敗：{e}")),
        }
    }

    // ── Context-Menu & Direct-Read Book Actions (#3) ─────────────────────────

    pub(super) fn read_book_directly(&mut self, book_id: i64, start_page: usize) {
        let Ok(detail) = self.db.get_book_detail(book_id) else {
            self.show_toast("找不到該本子的檔案資訊");
            return;
        };
        let (prev_id, next_id) = self.grid_model.adjacent_book_ids(book_id);
        let display_title = detail
            .display_title(self.settings.title_display_mode)
            .to_string();
        self.detail_book_id = Some(book_id);
        self.detail_file_path = Some(PathBuf::from(&detail.file_path));
        self.detail_title = display_title.clone();
        self.detail_source_url = detail.source_url.clone();
        self.detail_prev_book_id = prev_id;
        self.detail_next_book_id = next_id;
        if let Some(win) = self.win.upgrade() {
            win.set_detail_title(display_title.into());
        }
        self.open_reader_at_page(start_page);
    }

    pub(super) fn add_single_book_to_collection(&mut self, book_id: i64, col_id: i64) {
        match self.db.add_book_to_collection(col_id, book_id) {
            Ok(()) => {
                self.grid_model.update_favorite(book_id, true);
                self.refresh_sidebar();
                self.show_toast("已加入收藏夾");
            }
            Err(e) => self.show_toast(&format!("加入收藏夾失敗：{e}")),
        }
    }

    pub(super) fn set_single_book_rating(&mut self, book_id: i64, rating: u8) {
        match self.db.set_book_rating(book_id, rating) {
            Ok(()) => {
                self.grid_model.update_rating(book_id, rating);
                if self.detail_book_id == Some(book_id)
                    && let Some(win) = self.win.upgrade()
                {
                    win.set_detail_rating(i32::from(rating));
                }
            }
            Err(e) => self.show_toast(&format!("更新評分失敗：{e}")),
        }
    }

    pub(super) fn open_book_editor_from_library(&mut self, book_id: i64) {
        self.open_book_detail(book_id);
        self.open_manual_tag_editor();
    }

    pub(super) fn copy_book_title_by_id(&self, book_id: i64) {
        if let Some(title) = self.grid_model.book_display_title(book_id) {
            self.copy_text_with_toast(&title, "檔名／標題");
            return;
        }
        match self.db.get_book_detail(book_id) {
            Ok(detail) => {
                let title = detail.display_title(self.settings.title_display_mode);
                self.copy_text_with_toast(title, "檔名／標題");
            }
            Err(e) => self.show_toast(&format!("無法取得作品名稱：{e}")),
        }
    }

    pub(super) fn smart_match_single_book(&mut self, book_id: i64) {
        self.start_targeted_batch_match(&[book_id], "此作品");
    }

    pub(super) fn open_book_folder_by_id(&self, book_id: i64) {
        match self.db.get_book_detail(book_id) {
            Ok(detail) => win_platform::reveal_in_explorer(&PathBuf::from(detail.file_path)),
            Err(e) => self.show_toast(&format!("無法取得檔案路徑：{e}")),
        }
    }

    pub(super) fn remove_single_book_record(&mut self, book_id: i64) {
        match self.db.delete_books_by_ids(&[book_id]) {
            Ok(_) => {
                self.selected_ids.remove(&book_id);
                self.sync_selection_ui();
                self.refresh_sidebar();
                self.refresh_library();
                self.show_toast("已從書庫移除紀錄（原始檔案未受影響）");
            }
            Err(e) => self.show_toast(&format!("移除紀錄失敗：{e}")),
        }
    }

    // ── Drag-and-Drop Import (#1) & Mouse Back Navigation (#13) ──────────────

    pub(super) fn queue_dropped_path(&mut self, path: PathBuf) {
        self.pending_drop_paths.push(path);
        self.drop_debounce_timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_millis(120),
            || {
                with_controller(|ctrl| ctrl.flush_dropped_paths());
            },
        );
    }

    fn flush_dropped_paths(&mut self) {
        let paths = std::mem::take(&mut self.pending_drop_paths);
        if paths.is_empty() {
            return;
        }
        if self.is_scanning {
            self.show_toast("掃描進行中，請稍候再拖放導入");
            return;
        }
        self.is_scanning = true;
        if let Some(win) = self.win.upgrade() {
            win.set_is_scanning(true);
            win.set_scan_status_text(format!("正在導入拖放項目 ({})...", paths.len()).into());
        }

        let db_path = self.db_path.clone();
        let thumbs_dir = self.thumbs_dir.clone();
        let dict = self.translation_dict.clone();
        let preset = self.settings.thumb_quality;
        let single_drop = paths.len() == 1;

        let spawn_res = std::thread::Builder::new()
            .name("dv-drop-import".to_string())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    let mut bg_db = Database::open(&db_path)?;
                    scan_dropped_paths(&mut bg_db, &paths, &thumbs_dir, preset, dict.as_deref())
                }));
                let _ = slint::invoke_from_event_loop(move || {
                    with_controller(|ctrl| {
                        ctrl.is_scanning = false;
                        if let Some(win) = ctrl.win.upgrade() {
                            win.set_is_scanning(false);
                            win.set_scan_status_text(slint::SharedString::new());
                        }
                        match outcome {
                            Ok(Ok((rep, first_id))) => {
                                ctrl.refresh_sidebar();
                                ctrl.refresh_library();
                                if rep.added_or_updated == 0 {
                                    ctrl.show_toast("拖放項目中未找到支援的漫畫檔案或圖片資料夾");
                                    return;
                                }
                                ctrl.show_toast(&format!(
                                    "拖放導入完成：已匯入 {} 本",
                                    rep.added_or_updated
                                ));
                                if single_drop
                                    && rep.added_or_updated == 1
                                    && let Some(id) = first_id
                                {
                                    ctrl.open_book_detail(id);
                                }
                            }
                            Ok(Err(e)) => ctrl.show_toast(&format!("拖放導入失敗：{e}")),
                            Err(p) => ctrl.show_toast(&format!(
                                "拖放導入異常：{}",
                                format_panic_payload(p.as_ref())
                            )),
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
            self.show_toast(&format!("無法啟動拖放導入執行緒：{e}"));
        }
    }

    pub(super) fn handle_mouse_back_button(&mut self) {
        let Some(win) = self.win.upgrade() else {
            return;
        };
        if win.get_show_settings() {
            self.request_close_settings();
            return;
        }
        match win.get_active_view() {
            2 => self.exit_reader(),
            1 => {
                if win.get_detail_show_candidates() {
                    win.set_detail_show_candidates(false);
                } else if !win.get_detail_show_manual_editor() {
                    self.close_detail_to_library();
                }
            }
            3 => win.set_active_view(0),
            _ => {}
        }
    }
}
