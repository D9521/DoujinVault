//! In-reader HUD controls (#6), double-page/strip fine-tuning (#7),
//! page bookmarks & thumbnail drawer (#11), and per-book reading preferences (#12).

use super::AppController;
use crate::BookmarkItem;
use crate::workers::DetailThumbRequest;
use doujinvault_core::cache::compute_detail_page_thumb_width;
use doujinvault_core::model::{BookReaderPrefs, ReadingDirection, ViewMode};
use doujinvault_core::reader_nav::ScrollAnchor;
use slint::{ModelRc, VecModel};
use std::path::PathBuf;
use std::time::{Duration, Instant};

const STRIP_WIDTH_PRESETS: [u32; 4] = [850, 1100, 1400, 1800];
const END_OF_BOOK_ARM_SECS: u64 = 4;

impl AppController {
    /// Load per-book reader prefs, bookmarks, rating/favorite, and prev/next book availability.
    pub(super) fn load_reader_book_context(&mut self, book_id: i64) {
        let prefs = self.db.load_book_reader_prefs(book_id).unwrap_or_default();
        self.reader.view_mode = prefs.view_mode.unwrap_or(self.settings.default_view_mode);
        self.reader.reading_direction = prefs
            .reading_direction
            .unwrap_or(self.settings.reading_direction);
        self.reader.double_page_offset = prefs.double_page_offset;
        self.reader.double_page_single_cover = prefs
            .double_page_single_cover
            .unwrap_or(self.settings.double_page_single_cover);
        self.reader.strip_width_px = prefs
            .strip_width_px
            .unwrap_or_else(|| self.settings.clamped_strip_width_px());
        self.reader.drawer_open = false;
        self.reader.end_of_book_armed_at = None;

        let (prev_id, next_id) = self.grid_model.adjacent_book_ids(book_id);
        self.detail_prev_book_id = prev_id;
        self.detail_next_book_id = next_id;
        self.reader.has_prev_book = prev_id.is_some();
        self.reader.has_next_book = next_id.is_some();

        let (rating, is_fav) = self
            .db
            .get_book_detail(book_id)
            .map(|d| (d.rating, !d.collection_ids.is_empty()))
            .unwrap_or((0, false));

        let bookmarks = self.db.list_book_bookmarks(book_id).unwrap_or_default();
        self.reader.bookmarked_pages = bookmarks.iter().map(|b| b.page_index).collect();

        if let Some(win) = self.win.upgrade() {
            win.set_reader_rating(i32::from(rating));
            win.set_reader_is_favorited(is_fav);
            win.set_reader_has_prev_book(self.reader.has_prev_book);
            win.set_reader_has_next_book(self.reader.has_next_book);
            win.set_reader_is_rtl(self.reader.reading_direction == ReadingDirection::Rtl);
            win.set_reader_double_offset(i32::from(self.reader.double_page_offset));
            win.set_reader_single_cover(self.reader.double_page_single_cover);
            win.set_reader_strip_width_px(self.reader.strip_width_px as i32);
            win.set_reader_show_corner_page(self.settings.reader_show_corner_page);
            win.set_reader_slideshow_active(false);
            win.set_reader_slideshow_secs(self.settings.clamped_slideshow_secs() as i32);
            win.set_reader_show_drawer(false);
            win.set_reader_show_context_menu(false);
            win.set_reader_end_of_book_prompt(slint::SharedString::new());
        }
        self.sync_reader_bookmarks_ui();
    }

    pub(super) fn persist_active_book_prefs(&self) {
        let Some(book_id) = self.reader.active_book_id else {
            return;
        };
        let prefs = BookReaderPrefs {
            view_mode: (self.reader.view_mode != self.settings.default_view_mode)
                .then_some(self.reader.view_mode),
            reading_direction: (self.reader.reading_direction != self.settings.reading_direction)
                .then_some(self.reader.reading_direction),
            double_page_offset: self.reader.double_page_offset,
            double_page_single_cover: (self.reader.double_page_single_cover
                != self.settings.double_page_single_cover)
                .then_some(self.reader.double_page_single_cover),
            strip_width_px: (self.reader.strip_width_px != self.settings.clamped_strip_width_px())
                .then_some(self.reader.strip_width_px),
        };
        let _ = self.db.save_book_reader_prefs(book_id, &prefs);
    }

    // ── Bookmarks & Thumbnail Drawer (#11) ───────────────────────────────────

    pub(super) fn sync_reader_bookmarks_ui(&self) {
        let Some(win) = self.win.upgrade() else {
            return;
        };
        let cur = self.reader.current_page as u32;
        win.set_reader_current_page_bookmarked(self.reader.bookmarked_pages.contains(&cur));

        let Some(book_id) = self.reader.active_book_id else {
            win.set_reader_bookmarks(ModelRc::new(VecModel::<BookmarkItem>::default()));
            return;
        };
        let items: Vec<BookmarkItem> = self
            .db
            .list_book_bookmarks(book_id)
            .unwrap_or_default()
            .into_iter()
            .map(|b| BookmarkItem {
                page_index: b.page_index as i32,
                page_label: format!("第 {} 頁", b.page_index + 1).into(),
                note: b.note.into(),
            })
            .collect();
        win.set_reader_bookmarks(ModelRc::new(VecModel::from(items)));
    }

    pub(super) fn reader_toggle_bookmark(&mut self) {
        let Some(book_id) = self.reader.active_book_id else {
            return;
        };
        let page = self.reader.current_page as u32;
        match self.db.toggle_book_bookmark(book_id, page, "") {
            Ok(added) => {
                if added {
                    self.reader.bookmarked_pages.insert(page);
                    self.show_toast(&format!("已加入第 {} 頁書籤", page + 1));
                } else {
                    self.reader.bookmarked_pages.remove(&page);
                    self.show_toast(&format!("已移除第 {} 頁書籤", page + 1));
                }
                self.sync_reader_bookmarks_ui();
            }
            Err(e) => self.show_toast(&format!("書籤操作失敗：{e}")),
        }
    }

    pub(super) fn reader_remove_bookmark(&mut self, page_index: u32) {
        let Some(book_id) = self.reader.active_book_id else {
            return;
        };
        if let Err(e) = self.db.remove_book_bookmark(book_id, page_index) {
            self.show_toast(&format!("移除書籤失敗：{e}"));
            return;
        }
        self.reader.bookmarked_pages.remove(&page_index);
        self.sync_reader_bookmarks_ui();
    }

    pub(super) fn reader_toggle_drawer(&mut self) {
        let Some(book_id) = self.reader.active_book_id else {
            return;
        };
        self.reader.drawer_open = !self.reader.drawer_open;
        if let Some(win) = self.win.upgrade() {
            win.set_reader_show_drawer(self.reader.drawer_open);
        }
        if self.reader.drawer_open {
            self.stop_reader_slideshow();
            if let Ok(detail) = self.db.get_book_detail(book_id) {
                self.detail_gen = self.detail_gen.wrapping_add(1);
                let cur_gen = self.detail_gen;
                let dpi = self.window_scale_factor();
                self.detail_thumb_model
                    .set_decode_width(compute_detail_page_thumb_width(140, dpi));
                let _ = self.detail_thumb_tx.send(DetailThumbRequest::OpenBook {
                    book_gen: cur_gen,
                    path: PathBuf::from(&detail.file_path),
                });
                self.detail_thumb_model
                    .reset(self.reader.page_count, cur_gen);
                self.detail_thumb_model
                    .update_visible_window(0.0, self.reader.viewport_h, 0.0);
            }
        } else {
            self.detail_thumb_model.clear();
            let _ = self.detail_thumb_tx.try_send(DetailThumbRequest::CloseBook);
            if let Some(win) = self.win.upgrade() {
                win.invoke_focus_reader_view();
            }
        }
    }

    pub(super) fn on_reader_drawer_scrolled(&self, scroll_y: f32, visible_h: f32) {
        if !self.reader.drawer_open {
            return;
        }
        // Drawer shows 6 slots as 2 visual sub-rows (each ~158px => 316px per DetailThumbRow).
        let scaled_scroll = scroll_y * (218.0 / 316.0);
        let scaled_vh = visible_h * (218.0 / 316.0);
        self.detail_thumb_model
            .update_visible_window(scaled_scroll, scaled_vh, 0.0);
    }

    pub(super) fn reader_jump_page_text(&mut self, raw: &str) {
        let trimmed = raw.trim();
        let Ok(page_1based) = trimmed.parse::<usize>() else {
            self.show_toast("請輸入有效的頁碼數字");
            return;
        };
        if page_1based == 0 || page_1based > self.reader.page_count {
            self.show_toast(&format!("頁碼範圍為 1 ~ {}", self.reader.page_count.max(1)));
            return;
        }
        self.reader_jump_to(page_1based - 1, ScrollAnchor::Top);
        if let Some(win) = self.win.upgrade() {
            win.invoke_focus_reader_view();
        }
    }

    // ── In-Reader Rating, Favorite, Prev/Next Book & End-of-Book (#6) ────────

    pub(super) fn reader_set_rating(&mut self, rating: u8) {
        let Some(book_id) = self.reader.active_book_id else {
            return;
        };
        if let Err(e) = self.db.set_book_rating(book_id, rating) {
            self.show_toast(&format!("更新評分失敗：{e}"));
            return;
        }
        self.grid_model.update_rating(book_id, rating);
        if let Some(win) = self.win.upgrade() {
            win.set_reader_rating(i32::from(rating));
            win.set_detail_rating(i32::from(rating));
        }
    }

    pub(super) fn reader_toggle_favorite(&mut self) {
        let Some(book_id) = self.reader.active_book_id else {
            return;
        };
        match self.db.toggle_default_favorite(book_id) {
            Ok(is_fav) => {
                self.grid_model.update_favorite(book_id, is_fav);
                self.refresh_sidebar();
                if let Some(win) = self.win.upgrade() {
                    win.set_reader_is_favorited(is_fav);
                }
            }
            Err(e) => self.show_toast(&format!("收藏操作失敗：{e}")),
        }
    }

    pub(super) fn reader_navigate_adjacent_book(&mut self, is_next: bool) {
        let target_id = if is_next {
            self.detail_next_book_id
        } else {
            self.detail_prev_book_id
        };
        let Some(next_book_id) = target_id else {
            self.show_toast(if is_next {
                "已經是列表中的最後一本"
            } else {
                "已經是列表中的第一本"
            });
            return;
        };
        self.flush_reader_progress();
        let Ok(detail) = self.db.get_book_detail(next_book_id) else {
            return;
        };
        let start_page =
            (detail.last_read_page as usize).min(detail.page_count.saturating_sub(1) as usize);
        self.read_book_directly(next_book_id, start_page);
    }

    pub(super) fn clear_end_of_book_prompt(&mut self) {
        if self.reader.end_of_book_armed_at.take().is_some()
            && let Some(win) = self.win.upgrade()
        {
            win.set_reader_end_of_book_prompt(slint::SharedString::new());
        }
    }

    /// Two-step end-of-book handler: first flip on last page prompts; second flip within 4s opens next book.
    pub(super) fn handle_flip_past_last_page(&mut self) {
        let now = Instant::now();
        let recently_armed = self
            .reader
            .end_of_book_armed_at
            .is_some_and(|t| now.duration_since(t) <= Duration::from_secs(END_OF_BOOK_ARM_SECS));

        if recently_armed && self.reader.has_next_book {
            self.clear_end_of_book_prompt();
            self.reader_navigate_adjacent_book(true);
            return;
        }

        self.reader.end_of_book_armed_at = Some(now);
        let msg = if self.reader.has_next_book {
            "已到最後一頁 — 再按一次翻頁或點右側切換下一本"
        } else {
            "已到最後一頁（列表無下一本）"
        };
        if let Some(win) = self.win.upgrade() {
            win.set_reader_end_of_book_prompt(msg.into());
        }
    }

    // ── Live Layout & Direction Toggles (#7, #11, #12) ───────────────────────

    pub(super) fn reader_toggle_direction(&mut self) {
        self.reader.reading_direction = match self.reader.reading_direction {
            ReadingDirection::Rtl => ReadingDirection::Ltr,
            ReadingDirection::Ltr => ReadingDirection::Rtl,
        };
        if let Some(win) = self.win.upgrade() {
            win.set_reader_is_rtl(self.reader.reading_direction == ReadingDirection::Rtl);
        }
        self.persist_active_book_prefs();
        self.show_toast(if self.reader.reading_direction == ReadingDirection::Rtl {
            "已切換翻頁方向：右至左 (RTL)"
        } else {
            "已切換翻頁方向：左至右 (LTR)"
        });
    }

    pub(super) fn reader_toggle_double_offset(&mut self) {
        self.reader.double_page_offset = u8::from(self.reader.double_page_offset == 0);
        if let Some(win) = self.win.upgrade() {
            win.set_reader_double_offset(i32::from(self.reader.double_page_offset));
        }
        self.persist_active_book_prefs();
        if self.reader.view_mode == ViewMode::DoublePageRtl {
            self.dispatch_reader_load(None);
            self.project_current_reader_page(false);
        }
        self.show_toast(if self.reader.double_page_offset != 0 {
            "雙頁配對已偏移 +1 頁（修正跨頁錯位）"
        } else {
            "雙頁配對已恢復預設（偏移 0）"
        });
    }

    pub(super) fn reader_toggle_single_cover(&mut self) {
        self.reader.double_page_single_cover = !self.reader.double_page_single_cover;
        if let Some(win) = self.win.upgrade() {
            win.set_reader_single_cover(self.reader.double_page_single_cover);
        }
        self.persist_active_book_prefs();
        if self.reader.view_mode == ViewMode::DoublePageRtl {
            self.dispatch_reader_load(None);
            self.project_current_reader_page(false);
        }
    }

    pub(super) fn reader_cycle_strip_width(&mut self) {
        let next = STRIP_WIDTH_PRESETS
            .iter()
            .copied()
            .find(|&w| w > self.reader.strip_width_px)
            .unwrap_or(STRIP_WIDTH_PRESETS[0]);
        self.reader.strip_width_px = next;
        if let Some(win) = self.win.upgrade() {
            win.set_reader_strip_width_px(next as i32);
        }
        self.persist_active_book_prefs();
        if self.reader.view_mode == ViewMode::VerticalStrip {
            self.dispatch_reader_load(None);
        }
        self.show_toast(&format!("條漫最大寬度：{next}px"));
    }

    pub(super) fn reader_toggle_corner_page(&mut self) {
        self.settings.reader_show_corner_page = !self.settings.reader_show_corner_page;
        let _ = self.db.save_settings(&self.settings);
        if let Some(win) = self.win.upgrade() {
            win.set_reader_show_corner_page(self.settings.reader_show_corner_page);
        }
    }
}
