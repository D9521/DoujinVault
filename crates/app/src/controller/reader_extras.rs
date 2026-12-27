//! Reader convenience extras (#16):
//! - Auto-flip slideshow with configurable interval (zero polling when inactive)
//! - Save current page image to disk (native save dialog invoked outside RefCell)
//! - Copy current page image to system clipboard

use super::{AppController, with_controller};
use crate::win_platform;
use doujinvault_core::archive::{extract_page_encoded, open_book};
use doujinvault_core::cache::decode_raw_rgba;
use std::path::{Path, PathBuf};
use std::time::Duration;

pub(super) fn sanitize_filename_stem(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| match c {
            '<' | '>' | ':' | '"' | '/' | '\\' | '|' | '?' | '*' => '_',
            c if c.is_control() => '_',
            c => c,
        })
        .collect();
    let trimmed = cleaned.trim().trim_matches('.');
    if trimmed.is_empty() {
        "page".to_string()
    } else {
        trimmed.chars().take(60).collect()
    }
}

impl AppController {
    pub(super) fn stop_reader_slideshow(&mut self) {
        self.slideshow_timer.stop();
        if self.reader.slideshow_active {
            self.reader.slideshow_active = false;
            if let Some(win) = self.win.upgrade() {
                win.set_reader_slideshow_active(false);
            }
        }
    }

    pub(super) fn reader_toggle_slideshow(&mut self) {
        if self.reader.active_book_id.is_none() {
            return;
        }
        if self.reader.slideshow_active {
            self.stop_reader_slideshow();
            self.show_toast("已停止自動翻頁");
            return;
        }
        let secs = self.settings.clamped_slideshow_secs();
        self.reader.slideshow_active = true;
        self.start_slideshow_timer(secs);
        if let Some(win) = self.win.upgrade() {
            win.set_reader_slideshow_active(true);
            win.set_reader_slideshow_secs(secs as i32);
        }
        self.show_toast(&format!("已開啟自動翻頁（每 {secs} 秒，按 P 暫停）"));
    }

    pub(super) fn reader_set_slideshow_secs(&mut self, secs: u32) {
        let clamped = secs.clamp(2, 60);
        self.settings.reader_slideshow_secs = clamped;
        let _ = self.db.save_settings(&self.settings);
        if let Some(win) = self.win.upgrade() {
            win.set_reader_slideshow_secs(clamped as i32);
        }
        if self.reader.slideshow_active {
            self.start_slideshow_timer(clamped);
        }
        self.show_toast(&format!("自動翻頁間隔已設為 {clamped} 秒"));
    }

    fn start_slideshow_timer(&mut self, secs: u32) {
        self.slideshow_timer.start(
            slint::TimerMode::Repeated,
            Duration::from_secs(u64::from(secs.clamp(2, 60))),
            || {
                with_controller(|ctrl| ctrl.on_slideshow_tick());
            },
        );
    }

    fn on_slideshow_tick(&mut self) {
        if !self.reader.slideshow_active || self.reader.active_book_id.is_none() {
            self.stop_reader_slideshow();
            return;
        }
        let last_page = self.reader.page_count.saturating_sub(1);
        if self.reader.current_page >= last_page {
            self.stop_reader_slideshow();
            self.show_toast("自動翻頁已到達最後一頁");
            return;
        }
        self.reader_key_flip(true);
    }

    /// Resolve active book path, page index, and suggested export filename before
    /// invoking the native Save File dialog outside `RefCell`.
    pub(super) fn prepare_save_current_page(&self) -> Option<(PathBuf, usize, String, String)> {
        let book_id = self.reader.active_book_id?;
        let detail = self.db.get_book_detail(book_id).ok()?;
        let book_path = PathBuf::from(&detail.file_path);
        let page_idx = self.reader.current_page;
        let (_, ext, _) = extract_page_encoded(&book_path, page_idx).ok()?;
        let stem = sanitize_filename_stem(detail.display_title(self.settings.title_display_mode));
        let default_name = format!("{stem}_p{:03}.{ext}", page_idx + 1);
        Some((book_path, page_idx, default_name, ext.to_string()))
    }

    pub(super) fn execute_save_current_page(
        &self,
        book_path: &Path,
        page_idx: usize,
        dest_path: &Path,
    ) {
        match extract_page_encoded(book_path, page_idx) {
            Ok((bytes, _ext, _mime)) => match std::fs::write(dest_path, &bytes) {
                Ok(()) => {
                    let name = dest_path
                        .file_name()
                        .and_then(|n| n.to_str())
                        .unwrap_or("圖片");
                    self.show_toast(&format!("已另存目前頁面：{name}"));
                }
                Err(e) => self.show_toast(&format!("寫入圖片失敗：{e}")),
            },
            Err(e) => self.show_toast(&format!("讀取目前頁面失敗：{e}")),
        }
    }

    pub(super) fn reader_copy_current_page_image(&self) {
        let Some(book_id) = self.reader.active_book_id else {
            return;
        };
        let Ok(detail) = self.db.get_book_detail(book_id) else {
            self.show_toast("找不到目前書籍資料");
            return;
        };
        let book_path = PathBuf::from(&detail.file_path);
        let page_idx = self.reader.current_page;
        let mut container = match open_book(&book_path) {
            Ok(c) => c,
            Err(e) => {
                self.show_toast(&format!("開啟檔案失敗：{e}"));
                return;
            }
        };
        let payload = match container.load_page(page_idx, 2400, 3400) {
            Ok(p) => p,
            Err(e) => {
                self.show_toast(&format!("讀取頁面失敗：{e}"));
                return;
            }
        };
        let decoded = match decode_raw_rgba(payload) {
            Ok(img) => img,
            Err(e) => {
                self.show_toast(&format!("圖片解碼失敗：{e}"));
                return;
            }
        };
        if win_platform::copy_image_rgba_to_clipboard(decoded.width, decoded.height, &decoded.rgba)
        {
            self.show_toast(&format!(
                "已複製第 {} 頁圖片至剪貼簿（{}×{}）",
                page_idx + 1,
                decoded.width,
                decoded.height
            ));
        } else {
            self.show_toast("複製圖片至剪貼簿失敗");
        }
    }
}
