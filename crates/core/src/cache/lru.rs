//! Dual-pool hard-capped LRU caches (`PageCache` by byte budget, `ThumbCache` by item count)
//! plus `AtomicU64` generation counter for cancelling stale background decode jobs.

use crate::model::{ReaderResizeFilter, ReaderSharpenLevel};
use std::collections::{HashMap, VecDeque};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};

/// Render specification stored alongside each cached reader page so resizing,
/// view-mode changes, zoom, or quality changes automatically invalidate stale sizes.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct PageRenderKey {
    pub target_width: u32,
    pub target_height: u32,
    pub source_width: u32,
    pub source_height: u32,
    pub filter: ReaderResizeFilter,
    pub upscale_small_pages: bool,
    pub sharpen: ReaderSharpenLevel,
    pub is_double_spread: bool,
    pub config_hash: u64,
}

impl Default for PageRenderKey {
    fn default() -> Self {
        Self {
            target_width: 0,
            target_height: 0,
            source_width: 0,
            source_height: 0,
            filter: ReaderResizeFilter::Lanczos3,
            upscale_small_pages: true,
            sharpen: ReaderSharpenLevel::Off,
            is_double_spread: false,
            config_hash: 0,
        }
    }
}

impl PageRenderKey {
    pub fn from_image(img: &DecodedImage) -> Self {
        Self {
            target_width: img.width,
            target_height: img.height,
            source_width: img.width,
            source_height: img.height,
            ..Self::default()
        }
    }
}

#[derive(Debug, Clone)]
struct CachedPageEntry {
    image: DecodedImage,
    render_key: PageRenderKey,
}

/// Decoded RGBA8888 bitmap ready for Slint `SharedPixelBuffer` projection.
#[derive(Debug, Clone)]
pub struct DecodedImage {
    pub width: u32,
    pub height: u32,
    pub rgba: Arc<[u8]>,
}

impl DecodedImage {
    pub fn from_rgba(width: u32, height: u32, pixels: Vec<u8>) -> Self {
        Self {
            width,
            height,
            rgba: Arc::from(pixels),
        }
    }

    /// Exact uncompressed RGBA byte footprint (bounded by actual backing buffer size).
    pub fn byte_size(&self) -> usize {
        let dims_bytes = (self.width as usize)
            .saturating_mul(self.height as usize)
            .saturating_mul(4);
        self.rgba.len().max(dims_bytes)
    }

    /// Heuristic for detecting wide double-page spread scans (e.g. aspect > 1.2).
    pub fn is_wide_spread(&self) -> bool {
        self.height > 0 && (self.width as f32 / self.height as f32) > 1.2
    }
}

/// Hard-capped byte-budget LRU cache dedicated to the active book reader.
pub struct PageCache {
    max_bytes: usize,
    current_bytes: usize,
    entries: HashMap<usize, CachedPageEntry>,
    lru_order: VecDeque<usize>,
}

impl PageCache {
    pub fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes: max_bytes.max(1),
            current_bytes: 0,
            entries: HashMap::new(),
            lru_order: VecDeque::new(),
        }
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub fn current_bytes(&self) -> usize {
        self.current_bytes
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn set_max_bytes(&mut self, max_bytes: usize, pinned_page: Option<usize>) {
        self.max_bytes = max_bytes.max(1);
        self.evict_until_within_budget(0, pinned_page);
    }

    pub fn contains(&self, page_index: usize) -> bool {
        self.entries.contains_key(&page_index)
    }

    /// Check whether `page_index` is cached AND matches the exact `PageRenderKey`.
    pub fn contains_matching_key(&self, page_index: usize, expected: &PageRenderKey) -> bool {
        self.entries
            .get(&page_index)
            .is_some_and(|e| &e.render_key == expected)
    }

    /// Check whether `page_index` is cached AND matches the given `config_hash`
    /// (and optional expected `is_double_spread` layout mode).
    pub fn contains_matching_config(
        &self,
        page_index: usize,
        config_hash: u64,
        expected_double_spread: Option<bool>,
    ) -> bool {
        self.entries.get(&page_index).is_some_and(|e| {
            e.render_key.config_hash == config_hash
                && expected_double_spread.is_none_or(|exp| e.render_key.is_double_spread == exp)
        })
    }

    /// Read a cached page's `PageRenderKey` without cloning pixels or mutating LRU order.
    pub fn peek_render_key(&self, page_index: usize) -> Option<PageRenderKey> {
        self.entries.get(&page_index).map(|e| e.render_key)
    }

    pub fn get(&mut self, page_index: usize) -> Option<DecodedImage> {
        let img = self.entries.get(&page_index)?.image.clone();
        self.touch(page_index);
        Some(img)
    }

    pub fn get_with_key(&mut self, page_index: usize) -> Option<(DecodedImage, PageRenderKey)> {
        let entry = self.entries.get(&page_index)?;
        let out = (entry.image.clone(), entry.render_key);
        self.touch(page_index);
        Some(out)
    }

    /// Fetch a cached page only if its stored `PageRenderKey` equals `expected`.
    pub fn get_matching_key(
        &mut self,
        page_index: usize,
        expected: &PageRenderKey,
    ) -> Option<DecodedImage> {
        let img = {
            let entry = self.entries.get(&page_index)?;
            if &entry.render_key != expected {
                return None;
            }
            entry.image.clone()
        };
        self.touch(page_index);
        Some(img)
    }

    /// Insert a decoded page with default key while strictly respecting `max_bytes`.
    pub fn insert(&mut self, page_index: usize, img: DecodedImage, pinned_page: Option<usize>) {
        let key = PageRenderKey::from_image(&img);
        self.insert_with_key(page_index, img, key, pinned_page);
    }

    /// Insert a decoded page with its exact `PageRenderKey` while strictly respecting `max_bytes`.
    /// Evicts least-recently-used entries first, avoiding `pinned_page` unless required.
    pub fn insert_with_key(
        &mut self,
        page_index: usize,
        img: DecodedImage,
        render_key: PageRenderKey,
        pinned_page: Option<usize>,
    ) {
        let new_bytes = img.byte_size();

        if let Some(prev) = self.entries.remove(&page_index) {
            self.current_bytes = self.current_bytes.saturating_sub(prev.image.byte_size());
            self.lru_order.retain(|&k| k != page_index);
        }

        // If a single page itself exceeds the budget, clear everything else so only
        // the active page can be displayed without unbounded growth.
        if new_bytes > self.max_bytes {
            if pinned_page == Some(page_index) {
                self.clear();
                self.current_bytes = new_bytes;
                self.entries.insert(
                    page_index,
                    CachedPageEntry {
                        image: img,
                        render_key,
                    },
                );
                self.lru_order.push_back(page_index);
            }
            return;
        }

        self.evict_until_within_budget(new_bytes, pinned_page);
        self.current_bytes = self.current_bytes.saturating_add(new_bytes);
        self.entries.insert(
            page_index,
            CachedPageEntry {
                image: img,
                render_key,
            },
        );
        self.lru_order.push_back(page_index);
    }

    /// Drop cached pages whose `config_hash` does not match `active_config_hash`,
    /// optionally keeping `keep_pages` (e.g. current spread) to prevent flicker while re-rendering.
    pub fn invalidate_mismatched_config(&mut self, active_config_hash: u64, keep_pages: &[usize]) {
        let stale: Vec<usize> = self
            .entries
            .iter()
            .filter_map(|(&idx, entry)| {
                if entry.render_key.config_hash != active_config_hash && !keep_pages.contains(&idx)
                {
                    Some(idx)
                } else {
                    None
                }
            })
            .collect();
        for idx in stale {
            if let Some(evicted) = self.entries.remove(&idx) {
                self.current_bytes = self.current_bytes.saturating_sub(evicted.image.byte_size());
                self.lru_order.retain(|&k| k != idx);
            }
        }
    }

    /// Immediately free every cached page and shrink backing maps (called on reader exit).
    pub fn clear(&mut self) {
        self.entries.clear();
        self.entries.shrink_to_fit();
        self.lru_order.clear();
        self.lru_order.shrink_to_fit();
        self.current_bytes = 0;
    }

    fn touch(&mut self, page_index: usize) {
        if let Some(pos) = self.lru_order.iter().position(|&k| k == page_index) {
            self.lru_order.remove(pos);
        }
        self.lru_order.push_back(page_index);
    }

    fn evict_until_within_budget(&mut self, incoming_bytes: usize, pinned_page: Option<usize>) {
        let mut skipped_pinned = false;
        while self.current_bytes.saturating_add(incoming_bytes) > self.max_bytes {
            let Some(oldest) = self.lru_order.pop_front() else {
                break;
            };
            if pinned_page == Some(oldest) && !skipped_pinned && !self.lru_order.is_empty() {
                // Give the pinned current page a second chance and evict another page first.
                self.lru_order.push_back(oldest);
                skipped_pinned = true;
                continue;
            }
            if let Some(evicted) = self.entries.remove(&oldest) {
                self.current_bytes = self.current_bytes.saturating_sub(evicted.image.byte_size());
            }
        }
    }
}

/// Strict item-count + hard byte-budget LRU cache for library cover thumbnails
/// (default 120 items AND max 96 MB so HiDPI covers never grow memory unboundedly).
pub struct ThumbCache {
    max_items: usize,
    max_bytes: usize,
    current_bytes: usize,
    entries: HashMap<i64, DecodedImage>,
    lru_order: VecDeque<i64>,
}

impl ThumbCache {
    pub const DEFAULT_CAPACITY: usize = 120;
    pub const DEFAULT_MAX_BYTES: usize = 96 * 1024 * 1024;

    pub fn new(max_items: usize) -> Self {
        Self::with_limits(max_items, Self::DEFAULT_MAX_BYTES)
    }

    pub fn with_limits(max_items: usize, max_bytes: usize) -> Self {
        Self {
            max_items: max_items.max(1),
            max_bytes: max_bytes.max(1),
            current_bytes: 0,
            entries: HashMap::with_capacity(max_items.min(256)),
            lru_order: VecDeque::with_capacity(max_items.min(256)),
        }
    }

    pub fn len(&self) -> usize {
        self.entries.len()
    }

    pub fn is_empty(&self) -> bool {
        self.entries.is_empty()
    }

    pub fn max_bytes(&self) -> usize {
        self.max_bytes
    }

    pub fn total_bytes(&self) -> usize {
        self.current_bytes
    }

    pub fn get(&mut self, book_id: i64) -> Option<DecodedImage> {
        let img = self.entries.get(&book_id)?.clone();
        if let Some(pos) = self.lru_order.iter().position(|&k| k == book_id) {
            self.lru_order.remove(pos);
        }
        self.lru_order.push_back(book_id);
        Some(img)
    }

    pub fn remove(&mut self, book_id: i64) {
        if let Some(prev) = self.entries.remove(&book_id) {
            self.current_bytes = self.current_bytes.saturating_sub(prev.byte_size());
            self.lru_order.retain(|&k| k != book_id);
        }
    }

    pub fn insert(&mut self, book_id: i64, img: DecodedImage) {
        let new_bytes = img.byte_size();
        if let Some(prev) = self.entries.remove(&book_id) {
            self.current_bytes = self.current_bytes.saturating_sub(prev.byte_size());
            self.lru_order.retain(|&k| k != book_id);
        }

        if new_bytes > self.max_bytes {
            return;
        }

        while self.entries.len() >= self.max_items
            || self.current_bytes.saturating_add(new_bytes) > self.max_bytes
        {
            let Some(oldest) = self.lru_order.pop_front() else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest) {
                self.current_bytes = self.current_bytes.saturating_sub(evicted.byte_size());
            }
        }

        self.current_bytes = self.current_bytes.saturating_add(new_bytes);
        self.entries.insert(book_id, img);
        self.lru_order.push_back(book_id);
    }

    pub fn clear(&mut self) {
        self.entries.clear();
        self.lru_order.clear();
        self.current_bytes = 0;
    }
}

/// Lock-free monotonic generation counter used to cancel obsolete background decode tasks.
#[derive(Debug)]
pub struct GenerationCounter {
    counter: AtomicU64,
}

impl Default for GenerationCounter {
    fn default() -> Self {
        Self::new()
    }
}

impl GenerationCounter {
    pub fn new() -> Self {
        Self {
            counter: AtomicU64::new(1),
        }
    }

    pub fn current(&self) -> u64 {
        self.counter.load(Ordering::Acquire)
    }

    pub fn advance(&self) -> u64 {
        self.counter.fetch_add(1, Ordering::AcqRel) + 1
    }

    pub fn is_current(&self, gen_id: u64) -> bool {
        self.current() == gen_id
    }
}

/// Priority preload plan: current page `N`, then `N+1..=N+ahead`, then `N-1`.
pub fn plan_preload_indices_with_ahead(
    current: usize,
    total_pages: usize,
    ahead: usize,
) -> Vec<usize> {
    if total_pages == 0 || current >= total_pages {
        return Vec::new();
    }
    let clamped_ahead = ahead.clamp(1, 6);
    let mut plan = Vec::with_capacity(clamped_ahead + 2);
    plan.push(current);
    for offset in 1..=clamped_ahead {
        if current + offset < total_pages {
            plan.push(current + offset);
        }
    }
    if current > 0 {
        plan.push(current - 1);
    }
    plan
}

/// Priority preload plan: current page `N`, then `N+1`, `N+2`, `N-1`.
pub fn plan_preload_indices(current: usize, total_pages: usize) -> Vec<usize> {
    plan_preload_indices_with_ahead(current, total_pages, 2)
}

#[cfg(test)]
#[path = "lru_tests.rs"]
mod tests;
