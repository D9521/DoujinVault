//! View C (Reader) navigation: wheel/drag/edge clicks, strip scroll sync, zoom, and modes.

use super::{AppController, with_controller};
use crate::ui_helpers::{feedback_to_int, mode_to_int};
use doujinvault_core::model::{ReadingDirection, ViewMode};
use doujinvault_core::reader_nav::{
    NavAction, ScrollAnchor, compute_double_page_target_with_offset,
};
use slint::ComponentHandle;
use std::time::Duration;

impl AppController {
    pub(super) fn clear_strip_jump_state(&mut self) {
        self.reader.pending_strip_target = None;
        self.reader.last_programmatic_strip_y = None;
        self.strip_scroll_timer.stop();
        self.strip_model.set_jump_focus(None);
    }

    pub(super) fn apply_strip_scroll_to_page(&mut self, target_page: usize) {
        let Some(win) = self.win.upgrade() else {
            return;
        };
        self.reader.suppress_strip_scroll_events = true;
        win.invoke_scroll_reader_strip_to_page(target_page as i32);
        self.reader.suppress_strip_scroll_events = false;
        self.reader.last_programmatic_strip_y = Some(win.invoke_get_reader_strip_scroll_y());
    }

    pub(super) fn scroll_strip_to_page(&mut self, target_page: usize, schedule_followup: bool) {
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
                Duration::from_millis(16),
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

    pub(super) fn on_reader_strip_scrolled(&mut self, scroll_y: f32, list_content_height: f32) {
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
            if self.strip_scroll_timer.running() && self.reader.pending_strip_target == Some(page) {
                self.reader.last_programmatic_strip_y = Some(scroll_y);
                return;
            }
            self.clear_strip_jump_state();
        }
        if page != self.reader.current_page {
            self.reader.current_page = page;
            if let Some(win) = self.win.upgrade() {
                win.set_reader_current_page(page as i32);
            }
            self.schedule_progress_save();
        }
    }

    pub(super) fn on_reader_wheel(
        &mut self,
        delta_y_px: f32,
        ctrl_held: bool,
        vp_w: f32,
        vp_h: f32,
    ) {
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
                } else {
                    self.handle_flip_past_last_page();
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

    pub(super) fn on_reader_drag(&mut self, dx: f32, dy: f32, vp_w: f32, vp_h: f32) {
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

    pub(super) fn on_reader_edge_click(&mut self, is_right_edge: bool) {
        let go_next = match self.reader.reading_direction {
            ReadingDirection::Rtl => !is_right_edge,
            ReadingDirection::Ltr => is_right_edge,
        };
        self.reader_key_flip(go_next);
    }

    pub(super) fn reader_key_flip(&mut self, next: bool) {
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
                } else {
                    self.handle_flip_past_last_page();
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
            .unwrap_or_else(|e| e.into_inner())
            .get(self.reader.current_page)
            .is_some_and(|img| img.is_wide_spread());
        compute_double_page_target_with_offset(
            self.reader.current_page,
            self.reader.page_count,
            is_wide,
            self.reader.double_page_single_cover,
            self.reader.double_page_offset,
            going_next,
        )
    }

    pub(super) fn reader_jump_to(&mut self, target_page: usize, anchor: ScrollAnchor) {
        self.clear_end_of_book_prompt();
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
            win.set_reader_current_page_bookmarked(
                self.reader.bookmarked_pages.contains(&(clamped as u32)),
            );
        }
        self.schedule_progress_save();

        if self.reader.view_mode == ViewMode::VerticalStrip {
            self.scroll_strip_to_page(clamped, true);
            self.dispatch_reader_load(None);
        } else {
            self.dispatch_reader_load(None);
            self.project_current_reader_page(true);
        }
    }

    pub(super) fn reader_zoom_by(&mut self, delta: f32) {
        self.reader.zoom = (self.reader.zoom + delta).clamp(0.25, 4.0);
        if let Some(win) = self.win.upgrade() {
            win.set_reader_zoom(self.reader.zoom);
        }
        if self.reader.view_mode != ViewMode::VerticalStrip {
            self.recompute_reader_layout(false);
        }
        self.schedule_reader_rerender(100);
    }

    pub(super) fn reader_zoom_reset(&mut self) {
        self.reader.zoom = 1.0;
        self.reader.pan_x = 0.0;
        self.reader_rerender_timer.stop();
        if let Some(win) = self.win.upgrade() {
            win.set_reader_zoom(1.0);
            win.set_reader_pan_x(0.0);
        }
        if self.reader.view_mode != ViewMode::VerticalStrip {
            self.recompute_reader_layout(true);
        }
        self.dispatch_reader_load(None);
    }

    pub(super) fn reader_set_mode(&mut self, mode: ViewMode) {
        self.clear_strip_jump_state();
        self.reader.view_mode = mode;
        self.reader.zoom = 1.0;
        self.reader.pan_x = 0.0;
        self.reader.pending_anchor = ScrollAnchor::Top;
        self.reader.pending_anchor_applied = false;
        self.reader_rerender_timer.stop();
        if let Some(win) = self.win.upgrade() {
            win.set_reader_view_mode(mode_to_int(mode));
            win.set_reader_zoom(1.0);
        }
        self.persist_active_book_prefs();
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

    pub(super) fn reader_cycle_mode(&mut self) {
        let next = match self.reader.view_mode {
            ViewMode::FitWidth => ViewMode::FitHeight,
            ViewMode::FitHeight => ViewMode::DoublePageRtl,
            ViewMode::DoublePageRtl => ViewMode::VerticalStrip,
            ViewMode::VerticalStrip => ViewMode::FitWidth,
        };
        self.reader_set_mode(next);
    }

    pub(super) fn reader_toggle_fullscreen(&mut self) {
        self.reader.is_fullscreen = !self.reader.is_fullscreen;
        if let Some(win) = self.win.upgrade() {
            win.window().set_fullscreen(self.reader.is_fullscreen);
        }
        self.schedule_reader_rerender(120);
    }
}
