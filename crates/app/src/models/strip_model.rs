//! Vertical strip reader virtualized page model backed by `PageCache`.

use super::decoded_to_slint_image;
use crate::StripPageItem;
use doujinvault_core::cache::{PageCache, PageRenderKey};
#[cfg(test)]
use doujinvault_core::reader_nav::compute_strip_page_offset_y;
use doujinvault_core::reader_nav::{
    DEFAULT_STRIP_ASPECT_RATIO, compute_strip_page_at_scroll_y, map_listview_scroll_y_to_cumulative,
};
use slint::{Image, Model, ModelNotify, ModelTracker};
use std::cell::RefCell;
use std::collections::HashSet;
use std::rc::Rc;
use std::sync::{Arc, Mutex};

type PageRequester = Box<dyn Fn(usize)>;

const STRIP_JUMP_FOCUS_RADIUS: usize = 3;

fn extract_aspect_from_key(key: &PageRenderKey) -> Option<f32> {
    if key.source_width > 0 && key.source_height > 0 {
        Some(key.source_height as f32 / key.source_width as f32)
    } else if key.target_width > 0 && key.target_height > 0 {
        Some(key.target_height as f32 / key.target_width as f32)
    } else {
        None
    }
}

pub struct StripPageModel {
    page_count: RefCell<usize>,
    active: RefCell<bool>,
    aspect_ratios: RefCell<Vec<f32>>,
    expected_config_hash: RefCell<u64>,
    in_flight: RefCell<HashSet<usize>>,
    jump_focus_page: RefCell<Option<usize>>,
    page_cache: Arc<Mutex<PageCache>>,
    request_page: RefCell<Option<PageRequester>>,
    notify: ModelNotify,
}

impl StripPageModel {
    pub fn new(page_cache: Arc<Mutex<PageCache>>) -> Rc<Self> {
        Rc::new(Self {
            page_count: RefCell::new(0),
            active: RefCell::new(true),
            aspect_ratios: RefCell::new(Vec::new()),
            expected_config_hash: RefCell::new(0),
            in_flight: RefCell::new(HashSet::new()),
            jump_focus_page: RefCell::new(None),
            page_cache,
            request_page: RefCell::new(None),
            notify: ModelNotify::default(),
        })
    }

    pub fn set_requester(&self, f: impl Fn(usize) + 'static) {
        *self.request_page.borrow_mut() = Some(Box::new(f));
    }

    /// Enable or disable exposing rows to the Slint `ListView` without losing known
    /// page aspect ratios when switching between single/double-page and strip modes.
    pub fn set_active(&self, active: bool) {
        let mut guard = self.active.borrow_mut();
        if *guard == active {
            return;
        }
        *guard = active;
        drop(guard);
        self.in_flight.borrow_mut().clear();
        if active {
            self.seed_aspects_from_cache();
        }
        self.notify.reset();
    }

    /// Restrict on-demand decode requests to pages near `target_page` while an initial
    /// programmatic scroll is settling, preventing wasted decodes of page 0 on jump.
    pub fn set_jump_focus(&self, target_page: Option<usize>) {
        *self.jump_focus_page.borrow_mut() = target_page;
    }

    fn should_request_row(&self, row: usize) -> bool {
        match *self.jump_focus_page.borrow() {
            Some(target) => row.abs_diff(target) <= STRIP_JUMP_FOCUS_RADIUS,
            None => true,
        }
    }

    fn request_row_if_needed(&self, row: usize) {
        if !self.should_request_row(row) || !self.in_flight.borrow_mut().insert(row) {
            return;
        }
        if let Some(req) = self.request_page.borrow().as_ref() {
            req(row);
        }
    }

    fn seed_aspects_from_cache(&self) {
        let count = *self.page_count.borrow();
        if count == 0 {
            return;
        }
        let cache = self.page_cache.lock().unwrap_or_else(|e| e.into_inner());
        let mut ratios = self.aspect_ratios.borrow_mut();
        if ratios.len() != count {
            ratios.resize(count, DEFAULT_STRIP_ASPECT_RATIO);
        }
        for (row, slot) in ratios.iter_mut().enumerate() {
            if let Some(key) = cache.peek_render_key(row)
                && let Some(ar) = extract_aspect_from_key(&key)
            {
                *slot = ar;
            }
        }
    }

    pub fn set_render_config_hash(&self, config_hash: u64) {
        let mut guard = self.expected_config_hash.borrow_mut();
        if *guard == config_hash {
            return;
        }
        *guard = config_hash;
        drop(guard);
        self.in_flight.borrow_mut().clear();
        if *self.active.borrow() {
            self.notify.reset();
        }
    }

    pub fn set_page_count(&self, count: usize) {
        *self.page_count.borrow_mut() = count;
        *self.aspect_ratios.borrow_mut() = vec![DEFAULT_STRIP_ASPECT_RATIO; count];
        self.in_flight.borrow_mut().clear();
        if count > 0 {
            self.seed_aspects_from_cache();
        }
        self.notify.reset();
    }

    /// Update aspect ratio metadata from `PageCache` and notify the `ListView` row.
    /// Returns `true` if the stored aspect ratio for `page_index` changed meaningfully.
    pub fn notify_page_ready(&self, page_index: usize) -> bool {
        self.in_flight.borrow_mut().remove(&page_index);
        if page_index >= *self.page_count.borrow() {
            return false;
        }

        let new_aspect = self
            .page_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .peek_render_key(page_index)
            .and_then(|key| extract_aspect_from_key(&key));

        let mut aspect_changed = false;
        if let Some(ar) = new_aspect
            && let Some(slot) = self.aspect_ratios.borrow_mut().get_mut(page_index)
            && (*slot - ar).abs() > 1e-4
        {
            *slot = ar;
            aspect_changed = true;
        }

        if *self.active.borrow() {
            self.notify.row_changed(page_index);
        }
        aspect_changed
    }

    #[cfg(test)]
    pub fn page_offset_y(&self, page_index: usize, viewport_w: f32, dpi_scale: f32) -> f32 {
        let ratios = self.aspect_ratios.borrow();
        compute_strip_page_offset_y(page_index, &ratios, viewport_w, dpi_scale)
    }

    pub fn page_at_listview_scroll(
        &self,
        scroll_y: f32,
        list_content_height: f32,
        viewport_h: f32,
        viewport_w: f32,
        dpi_scale: f32,
    ) -> usize {
        let ratios = self.aspect_ratios.borrow();
        let cumulative_y = map_listview_scroll_y_to_cumulative(
            scroll_y,
            list_content_height,
            &ratios,
            viewport_w,
            dpi_scale,
        );
        compute_strip_page_at_scroll_y(cumulative_y, viewport_h, &ratios, viewport_w, dpi_scale)
    }
}

impl Model for StripPageModel {
    type Data = StripPageItem;

    fn row_count(&self) -> usize {
        if *self.active.borrow() {
            *self.page_count.borrow()
        } else {
            0
        }
    }

    fn row_data(&self, row: usize) -> Option<Self::Data> {
        if !*self.active.borrow() || row >= *self.page_count.borrow() {
            return None;
        }
        let cached = self
            .page_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get_with_key(row);
        let expected_hash = *self.expected_config_hash.borrow();

        let Some((img, key)) = cached else {
            let stored_aspect = self
                .aspect_ratios
                .borrow()
                .get(row)
                .copied()
                .unwrap_or(DEFAULT_STRIP_ASPECT_RATIO);
            self.request_row_if_needed(row);
            return Some(StripPageItem {
                page_index: row as i32,
                img: Image::default(),
                aspect_ratio: stored_aspect,
            });
        };

        let aspect = extract_aspect_from_key(&key).unwrap_or_else(|| {
            if img.width > 0 {
                img.height as f32 / img.width as f32
            } else {
                DEFAULT_STRIP_ASPECT_RATIO
            }
        });
        if let Some(slot) = self.aspect_ratios.borrow_mut().get_mut(row) {
            *slot = aspect;
        }
        if expected_hash != 0 && key.config_hash != expected_hash {
            self.request_row_if_needed(row);
        }
        Some(StripPageItem {
            page_index: row as i32,
            img: decoded_to_slint_image(&img),
            aspect_ratio: aspect,
        })
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
