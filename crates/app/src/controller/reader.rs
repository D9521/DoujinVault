//! View C (Reader) lifecycle, 1:1 physical-pixel rendering, double-spread projection,
//! debounced progress persistence, and clean teardown.

use super::{AppController, with_controller};
use crate::models::decoded_to_slint_image;
use crate::ui_helpers::{feedback_to_int, mode_to_int};
use crate::win_platform;
use crate::workers::{DetailThumbRequest, ReaderCommand, ReaderEvent};
use doujinvault_core::cache::{
    DecodedImage, PageRenderKey, ReaderRenderConfig, compute_reader_page_layout_with_strip_width,
    plan_preload_indices_with_ahead,
};
use doujinvault_core::model::ViewMode;
use doujinvault_core::reader_nav::{ScrollAnchor, should_show_double_spread_with_offset};
use slint::{ComponentHandle, Image};
use std::time::Duration;

const PROGRESS_SAVE_DEBOUNCE_MS: u64 = 2_000;

fn source_dimensions(img: &DecodedImage, key: &PageRenderKey) -> (u32, u32) {
    if key.source_width > 0 && key.source_height > 0 {
        (key.source_width, key.source_height)
    } else {
        (img.width, img.height)
    }
}

impl AppController {
    pub(super) fn sync_reader_viewport_from_window(&mut self) {
        let Some(win) = self.win.upgrade() else {
            return;
        };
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

    pub(super) fn current_reader_render_config(&self) -> ReaderRenderConfig {
        ReaderRenderConfig::new(
            self.reader.viewport_w,
            self.reader.viewport_h,
            self.reader.dpi_scale,
            self.reader.view_mode,
            self.reader.zoom,
            self.reader.double_page_single_cover,
            self.settings.reader_resize_filter,
            self.settings.reader_upscale_small_pages,
            self.settings.reader_sharpen,
        )
        .with_double_page_offset(self.reader.double_page_offset)
        .with_strip_width_px(self.reader.strip_width_px)
    }

    pub(super) fn publish_strip_render_config(&self, config: ReaderRenderConfig) {
        let mut strip_cfg = config;
        strip_cfg.view_mode = ViewMode::VerticalStrip;
        *self
            .strip_render_config
            .lock()
            .unwrap_or_else(|e| e.into_inner()) = strip_cfg;
        self.strip_model
            .set_render_config_hash(strip_cfg.signature_hash());
    }

    pub(super) fn dispatch_reader_load(&mut self, force_solo_page: Option<usize>) {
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

    pub(super) fn schedule_reader_rerender(&mut self, delay_ms: u64) {
        if self.reader.active_book_id.is_none() {
            return;
        }
        self.reader_rerender_timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_millis(delay_ms),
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
            .unwrap_or_else(|e| e.into_inner())
            .contains_matching_config(cur, config.signature_hash(), None);
        if config == self.reader.last_render_config && cur_matches {
            return;
        }
        self.dispatch_reader_load(None);
    }

    pub(super) fn on_reader_viewport_resized(&mut self, w: f32, h: f32) {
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

        if self.reader.active_book_id.is_none() {
            return;
        }
        self.recompute_reader_layout(false);
        if !changed {
            return;
        }
        if self.reader.view_mode == ViewMode::VerticalStrip
            && let Some(target) = self.reader.pending_strip_target
        {
            self.apply_strip_scroll_to_page(target);
        }
        self.schedule_reader_rerender(100);
    }

    pub(super) fn open_reader_at_page(&mut self, start_page: usize) {
        let (Some(book_id), Some(path)) = (self.detail_book_id, self.detail_file_path.clone())
        else {
            return;
        };

        self.release_detail_resources();
        self.reader_rerender_timer.stop();
        self.progress_save_timer.stop();
        self.stop_reader_slideshow();
        self.clear_strip_jump_state();

        let gen_id = self.reader_gen.advance();
        self.reader.active_book_id = Some(book_id);
        self.reader.current_page = start_page;
        self.reader.last_saved_progress = Some((book_id, start_page as u32));
        self.load_reader_book_context(book_id);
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

    pub(super) fn handle_reader_event(&mut self, event: ReaderEvent) {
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

    fn compute_double_spread_dims(
        &self,
        src_w: u32,
        src_h: u32,
        sec: &DecodedImage,
        sec_key: &PageRenderKey,
    ) -> (f32, f32, f32, f32) {
        let (sec_src_w, sec_src_h) = source_dimensions(sec, sec_key);
        let p_layout = compute_reader_page_layout_with_strip_width(
            src_w,
            src_h,
            self.reader.viewport_w,
            self.reader.viewport_h,
            self.reader.dpi_scale,
            ViewMode::DoublePageRtl,
            self.reader.zoom,
            true,
            self.reader.strip_width_px,
        );
        let s_layout = compute_reader_page_layout_with_strip_width(
            sec_src_w,
            sec_src_h,
            self.reader.viewport_w,
            self.reader.viewport_h,
            self.reader.dpi_scale,
            ViewMode::DoublePageRtl,
            self.reader.zoom,
            true,
            self.reader.strip_width_px,
        );
        let (pw, ph) = p_layout.snapped_logical_size(self.reader.dpi_scale);
        let (sw, sh) = s_layout.snapped_logical_size(self.reader.dpi_scale);
        (pw, ph, sw, sh)
    }

    pub(super) fn project_current_reader_page(&mut self, apply_anchor: bool) {
        let cur = self.reader.current_page;
        let primary = self
            .page_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_with_key(cur);
        let Some((img, primary_key)) = primary else {
            return;
        };

        let show_double = self.reader.view_mode == ViewMode::DoublePageRtl
            && should_show_double_spread_with_offset(
                cur,
                self.reader.page_count,
                img.is_wide_spread(),
                self.reader.double_page_single_cover,
                self.reader.double_page_offset,
            );

        let partner_entry = show_double
            .then(|| {
                self.page_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get_with_key(cur + 1)
            })
            .flatten();
        let partner_is_wide = partner_entry
            .as_ref()
            .is_some_and(|(next_img, _)| next_img.is_wide_spread());
        let secondary_opt = partner_entry.filter(|(next_img, _)| !next_img.is_wide_spread());

        let slint_primary = decoded_to_slint_image(&img);
        let (src_w, src_h) = source_dimensions(&img, &primary_key);

        let (slint_secondary, has_secondary, double_dims) = match secondary_opt {
            Some((sec, sec_key)) => {
                let dims = self.compute_double_spread_dims(src_w, src_h, &sec, &sec_key);
                (decoded_to_slint_image(&sec), true, Some(dims))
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

        if self.reader.view_mode == ViewMode::DoublePageRtl
            && !has_secondary
            && partner_is_wide
            && primary_key.is_double_spread
        {
            self.dispatch_reader_load(Some(cur));
        }
    }

    pub(super) fn recompute_reader_layout(&mut self, reset_anchor: bool) {
        let cur = self.reader.current_page;
        let primary = self
            .page_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_with_key(cur);
        let Some((img, primary_key)) = primary else {
            return;
        };
        let (src_w, src_h) = source_dimensions(&img, &primary_key);
        self.recompute_dims_for_image(src_w, src_h);
        if reset_anchor {
            let m = self.reader.metrics();
            self.reader
                .navigator
                .apply_page_anchor(ScrollAnchor::Top, m);
        }

        let show_double = self.reader.view_mode == ViewMode::DoublePageRtl
            && should_show_double_spread_with_offset(
                cur,
                self.reader.page_count,
                img.is_wide_spread(),
                self.reader.double_page_single_cover,
                self.reader.double_page_offset,
            );
        let double_dims = show_double
            .then(|| {
                self.page_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .get_with_key(cur + 1)
            })
            .flatten()
            .filter(|(next_img, _)| !next_img.is_wide_spread())
            .map(|(sec, sec_key)| self.compute_double_spread_dims(src_w, src_h, &sec, &sec_key));

        if let Some(win) = self.win.upgrade() {
            if let Some((pw, ph, sw, sh)) = double_dims {
                win.set_reader_double_primary_w(pw);
                win.set_reader_double_primary_h(ph);
                win.set_reader_double_secondary_w(sw);
                win.set_reader_double_secondary_h(sh);
                self.reader.content_w = pw + sw + 4.0;
                self.reader.content_h = ph.max(sh);
            }
            win.set_reader_content_w(self.reader.content_w);
            win.set_reader_content_h(self.reader.content_h);
            win.set_reader_scroll_y(self.reader.navigator.scroll_y());
            win.set_reader_zoom(self.reader.zoom);
            win.set_reader_pan_x(self.reader.pan_x);
        }
    }

    fn recompute_dims_for_image(&mut self, src_w: u32, src_h: u32) {
        let layout = compute_reader_page_layout_with_strip_width(
            src_w,
            src_h,
            self.reader.viewport_w,
            self.reader.viewport_h,
            self.reader.dpi_scale,
            self.reader.view_mode,
            self.reader.zoom,
            false,
            self.reader.strip_width_px,
        );
        let (snapped_w, snapped_h) = layout.snapped_logical_size(self.reader.dpi_scale);
        self.reader.content_w = snapped_w;
        self.reader.content_h = snapped_h;
        let vp_w = self.reader.viewport_w.max(320.0);
        let max_pan = ((self.reader.content_w - vp_w) * 0.5).max(0.0);
        self.reader.pan_x = self.reader.pan_x.clamp(-max_pan, max_pan);
    }

    /// Schedule a single-shot debounced DB write so rapid flipping does not hammer SSD.
    pub(super) fn schedule_progress_save(&mut self) {
        if self.reader.active_book_id.is_none() {
            return;
        }
        self.progress_save_timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_millis(PROGRESS_SAVE_DEBOUNCE_MS),
            || {
                with_controller(|ctrl| ctrl.flush_reader_progress());
            },
        );
    }

    /// Persist reader progress only when it actually changed since the last write.
    pub(super) fn flush_reader_progress(&mut self) {
        let Some(bid) = self.reader.active_book_id else {
            return;
        };
        let page = self.reader.current_page as u32;
        if self.reader.last_saved_progress == Some((bid, page)) {
            return;
        }
        if let Err(err) = self.db.update_read_progress(bid, page) {
            eprintln!("[dv-reader] failed to save read progress: {err}");
            return;
        }
        self.reader.last_saved_progress = Some((bid, page));
        self.grid_model.update_read_progress(bid, page);
    }

    pub(super) fn exit_reader(&mut self) {
        self.reader_rerender_timer.stop();
        self.progress_save_timer.stop();
        self.stop_reader_slideshow();
        self.clear_strip_jump_state();
        self.flush_reader_progress();
        let saved_book_id = self.reader.active_book_id.take();
        self.reader.last_saved_progress = None;

        self.reader_gen.advance();
        let _ = self.reader_tx.send(ReaderCommand::CloseBook);
        self.page_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.strip_model.set_active(false);
        self.strip_model.set_page_count(0);
        self.reader.drawer_open = false;
        self.reader.end_of_book_armed_at = None;
        self.detail_thumb_model.clear();
        let _ = self.detail_thumb_tx.try_send(DetailThumbRequest::CloseBook);

        if let Some(win) = self.win.upgrade() {
            if self.reader.is_fullscreen {
                self.reader.is_fullscreen = false;
                win.window().set_fullscreen(false);
            }
            win.invoke_scroll_reader_strip_to_page(0);
            win.set_reader_primary_image(Image::default());
            win.set_reader_secondary_image(Image::default());
            win.set_reader_show_secondary(false);
            win.set_reader_show_drawer(false);
            win.set_reader_show_context_menu(false);
            win.set_reader_slideshow_active(false);
            win.set_reader_end_of_book_prompt(slint::SharedString::new());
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
}
