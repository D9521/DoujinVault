//! Virtualized Slint `Model` implementations for 20,000+ books and lazy page thumbnails.

use crate::workers::{DetailThumbRequest, ThumbRequest};
use crate::{BookCardData, GridRowData, PageThumbRow, PageThumbSlot, StripPageItem};
use crossbeam_channel::Sender;
use doujinvault_core::cache::{DecodedImage, PageCache, PageRenderKey, ThumbCache};
use doujinvault_core::model::BookSummary;
use doujinvault_core::reader_nav::{
    DEFAULT_STRIP_ASPECT_RATIO, compute_detail_thumb_visible_rows, compute_strip_page_at_scroll_y,
    compute_strip_page_offset_y, map_listview_scroll_y_to_cumulative,
};
use slint::{Image, Model, ModelNotify, ModelTracker, Rgba8Pixel, SharedPixelBuffer};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

/// Convert a `DecodedImage` (RGBA8888) into a `slint::Image`.
pub fn decoded_to_slint_image(img: &DecodedImage) -> Image {
    if img.width == 0 || img.height == 0 {
        return Image::default();
    }
    let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(&img.rgba, img.width, img.height);
    Image::from_rgba8(buf)
}

fn empty_card() -> BookCardData {
    BookCardData {
        valid: false,
        id: -1,
        title: slint::SharedString::new(),
        format_badge: slint::SharedString::new(),
        language_badge: slint::SharedString::new(),
        page_count: 0,
        rating: 0,
        progress_ratio: 0.0,
        is_favorited: false,
        cover: Image::default(),
    }
}

/// Custom virtualized row-projection `slint::Model` for responsive 3..=7 column grids.
///
/// Only visible rows queried by Slint's `ListView` trigger background WebP decoding,
/// keeping memory constant even with 20,000+ books.
pub struct BookGridRowModel {
    books: RefCell<Vec<BookSummary>>,
    columns: RefCell<usize>,
    decode_width: RefCell<u32>,
    prefer_jp_title: RefCell<bool>,
    thumb_cache: Arc<Mutex<ThumbCache>>,
    in_flight: RefCell<HashSet<i64>>,
    thumb_tx: Sender<ThumbRequest>,
    notify: ModelNotify,
}

impl BookGridRowModel {
    pub fn new(thumb_cache: Arc<Mutex<ThumbCache>>, thumb_tx: Sender<ThumbRequest>) -> Rc<Self> {
        Rc::new(Self {
            books: RefCell::new(Vec::new()),
            columns: RefCell::new(5),
            decode_width: RefCell::new(320),
            prefer_jp_title: RefCell::new(false),
            thumb_cache,
            in_flight: RefCell::new(HashSet::new()),
            thumb_tx,
            notify: ModelNotify::default(),
        })
    }

    pub fn set_books(&self, new_books: Vec<BookSummary>) {
        *self.books.borrow_mut() = new_books;
        self.in_flight.borrow_mut().clear();
        self.notify.reset();
    }

    pub fn set_columns(&self, cols: usize) {
        let clamped = cols.clamp(3, 7);
        let mut guard = self.columns.borrow_mut();
        if *guard != clamped {
            *guard = clamped;
            drop(guard);
            self.notify.reset();
        }
    }

    pub fn set_decode_width(&self, target_width: u32) {
        let clamped = target_width.clamp(220, 720);
        let prev = *self.decode_width.borrow();
        if prev.abs_diff(clamped) >= 24 {
            *self.decode_width.borrow_mut() = clamped;
            if let Ok(mut cache) = self.thumb_cache.lock() {
                cache.clear();
            }
            self.in_flight.borrow_mut().clear();
            self.notify.reset();
        }
    }

    pub fn set_prefer_jp_title(&self, prefer_jp: bool) {
        let mut guard = self.prefer_jp_title.borrow_mut();
        if *guard != prefer_jp {
            *guard = prefer_jp;
            drop(guard);
            self.notify.reset();
        }
    }

    pub fn invalidate_thumbs(&self) {
        if let Ok(mut cache) = self.thumb_cache.lock() {
            cache.clear();
        }
        self.in_flight.borrow_mut().clear();
        self.notify.reset();
    }

    pub fn columns(&self) -> usize {
        *self.columns.borrow()
    }

    pub fn update_favorite(&self, book_id: i64, is_fav: bool) {
        let mut books = self.books.borrow_mut();
        if let Some(pos) = books.iter().position(|b| b.id == book_id) {
            books[pos].is_favorited = is_fav;
            let row = pos / self.columns();
            drop(books);
            self.notify.row_changed(row);
        }
    }

    pub fn update_rating(&self, book_id: i64, rating: u8) {
        let mut books = self.books.borrow_mut();
        if let Some(pos) = books.iter().position(|b| b.id == book_id) {
            books[pos].rating = rating;
            let row = pos / self.columns();
            drop(books);
            self.notify.row_changed(row);
        }
    }

    pub fn update_read_progress(&self, book_id: i64, last_read_page: u32) {
        let mut books = self.books.borrow_mut();
        if let Some(pos) = books.iter().position(|b| b.id == book_id) {
            books[pos].last_read_page = last_read_page;
            let row = pos / self.columns();
            drop(books);
            self.notify.row_changed(row);
        }
    }

    pub fn adjacent_book_ids(&self, book_id: i64) -> (Option<i64>, Option<i64>) {
        let books = self.books.borrow();
        let Some(pos) = books.iter().position(|b| b.id == book_id) else {
            return (None, None);
        };
        let prev = pos.checked_sub(1).and_then(|i| books.get(i)).map(|b| b.id);
        let next = books.get(pos + 1).map(|b| b.id);
        (prev, next)
    }

    pub fn on_thumb_ready(&self, book_id: i64) {
        self.in_flight.borrow_mut().remove(&book_id);
        let books = self.books.borrow();
        if let Some(pos) = books.iter().position(|b| b.id == book_id) {
            let row = pos / self.columns();
            drop(books);
            self.notify.row_changed(row);
        }
    }

    fn build_card(&self, book: &BookSummary) -> BookCardData {
        let target_width = *self.decode_width.borrow();
        let cover = {
            let mut cache = self
                .thumb_cache
                .lock()
                .unwrap_or_else(|e| e.into_inner());
            if let Some(decoded) = cache.get(book.id) {
                decoded_to_slint_image(&decoded)
            } else {
                drop(cache);
                if !book.thumb_rel_path.is_empty()
                    && self.in_flight.borrow_mut().insert(book.id)
                    && self
                        .thumb_tx
                        .try_send(ThumbRequest {
                            book_id: book.id,
                            thumb_rel_path: book.thumb_rel_path.clone(),
                            target_width,
                        })
                        .is_err()
                {
                    self.in_flight.borrow_mut().remove(&book.id);
                }
                Image::default()
            }
        };

        let progress_ratio = if book.last_read_page > 0 && book.page_count > 0 {
            ((book.last_read_page + 1) as f32 / book.page_count as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };

        let display_title =
            if *self.prefer_jp_title.borrow() && !book.title_jp.trim().is_empty() {
                &book.title_jp
            } else {
                &book.title
            };

        BookCardData {
            valid: true,
            id: book.id as i32,
            title: display_title.into(),
            format_badge: book.file_format.display_badge().into(),
            language_badge: book.language_badge.clone().into(),
            page_count: book.page_count as i32,
            rating: book.rating as i32,
            progress_ratio,
            is_favorited: book.is_favorited,
            cover,
        }
    }
}

impl Model for BookGridRowModel {
    type Data = GridRowData;

    fn row_count(&self) -> usize {
        let len = self.books.borrow().len();
        let cols = *self.columns.borrow();
        len.div_ceil(cols)
    }

    fn row_data(&self, row: usize) -> Option<Self::Data> {
        let books = self.books.borrow();
        let cols = *self.columns.borrow();
        let start = row.checked_mul(cols)?;
        if start >= books.len() {
            return None;
        }

        let slot = |offset: usize| -> BookCardData {
            if offset < cols
                && let Some(book) = books.get(start + offset)
            {
                self.build_card(book)
            } else {
                empty_card()
            }
        };

        Some(GridRowData {
            row_index: row as i32,
            c0: slot(0),
            c1: slot(1),
            c2: slot(2),
            c3: slot(3),
            c4: slot(4),
            c5: slot(5),
            c6: slot(6),
        })
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

// ── Detail Page Lazy Thumbnail Strip Model ───────────────────────────────────

const DETAIL_THUMB_COLS: usize = 6;
const MAX_DECODED_DETAIL_THUMBS: usize = 96;
const INITIAL_PRELOAD_DETAIL_ROWS: usize = 4;

fn empty_thumb_slot() -> PageThumbSlot {
    PageThumbSlot {
        valid: false,
        page_index: -1,
        page_label: slint::SharedString::new(),
        thumb: Image::default(),
    }
}

pub struct DetailThumbRowModel {
    page_count: RefCell<usize>,
    book_gen: RefCell<u64>,
    decode_width: RefCell<u32>,
    visible_rows: RefCell<Option<(usize, usize)>>,
    decoded: RefCell<HashMap<usize, Image>>,
    lru_order: RefCell<VecDeque<usize>>,
    in_flight: RefCell<HashSet<usize>>,
    tx: Sender<DetailThumbRequest>,
    notify: ModelNotify,
}

impl DetailThumbRowModel {
    pub fn new(tx: Sender<DetailThumbRequest>) -> Rc<Self> {
        Rc::new(Self {
            page_count: RefCell::new(0),
            book_gen: RefCell::new(0),
            decode_width: RefCell::new(320),
            visible_rows: RefCell::new(None),
            decoded: RefCell::new(HashMap::new()),
            lru_order: RefCell::new(VecDeque::new()),
            in_flight: RefCell::new(HashSet::new()),
            tx,
            notify: ModelNotify::default(),
        })
    }

    pub fn set_decode_width(&self, target_width: u32) {
        *self.decode_width.borrow_mut() = target_width.clamp(220, 640);
    }

    pub fn reset(&self, page_count: usize, book_gen: u64) {
        *self.page_count.borrow_mut() = page_count;
        *self.book_gen.borrow_mut() = book_gen;
        let total_rows = page_count.div_ceil(DETAIL_THUMB_COLS);
        *self.visible_rows.borrow_mut() = if total_rows > 0 {
            Some((0, INITIAL_PRELOAD_DETAIL_ROWS.min(total_rows) - 1))
        } else {
            None
        };
        self.decoded.borrow_mut().clear();
        self.lru_order.borrow_mut().clear();
        self.in_flight.borrow_mut().clear();
        self.notify.reset();
    }

    pub fn clear(&self) {
        self.reset(0, 0);
    }

    /// Update the active viewport row window as the unified `DetailView` scrolls,
    /// enqueuing background decodes only for visible rows and their preload buffer.
    pub fn update_visible_window(&self, scroll_y: f32, visible_height: f32, grid_top_y: f32) {
        let total = *self.page_count.borrow();
        let total_rows = total.div_ceil(DETAIL_THUMB_COLS);
        let Some((start, end)) =
            compute_detail_thumb_visible_rows(scroll_y, visible_height, grid_top_y, total_rows)
        else {
            *self.visible_rows.borrow_mut() = None;
            return;
        };

        *self.visible_rows.borrow_mut() = Some((start, end));
        let gen_id = *self.book_gen.borrow();
        let target_width = *self.decode_width.borrow();
        let decoded = self.decoded.borrow();
        let mut in_flight = self.in_flight.borrow_mut();

        for row in start..=end {
            let row_start = row * DETAIL_THUMB_COLS;
            let row_end = (row_start + DETAIL_THUMB_COLS).min(total);
            for idx in row_start..row_end {
                if !decoded.contains_key(&idx) && in_flight.insert(idx) {
                    let _ = self.tx.try_send(DetailThumbRequest::DecodePage {
                        book_gen: gen_id,
                        page_index: idx,
                        target_width,
                    });
                }
            }
        }
    }

    pub fn on_page_thumb_ready(&self, book_gen: u64, page_index: usize, img: DecodedImage) {
        if *self.book_gen.borrow() != book_gen {
            return;
        }
        self.in_flight.borrow_mut().remove(&page_index);
        let mut evicted_row = None;
        let mut decoded = self.decoded.borrow_mut();
        let mut order = self.lru_order.borrow_mut();
        if decoded.contains_key(&page_index) {
            order.retain(|&idx| idx != page_index);
        } else if decoded.len() >= MAX_DECODED_DETAIL_THUMBS
            && let Some(oldest) = order.pop_front()
        {
            decoded.remove(&oldest);
            evicted_row = Some(oldest / DETAIL_THUMB_COLS);
        }
        decoded.insert(page_index, decoded_to_slint_image(&img));
        order.push_back(page_index);
        drop(order);
        drop(decoded);
        let ready_row = page_index / DETAIL_THUMB_COLS;
        self.notify.row_changed(ready_row);
        if let Some(ev_row) = evicted_row
            && ev_row != ready_row
        {
            self.notify.row_changed(ev_row);
        }
    }
}

impl Model for DetailThumbRowModel {
    type Data = PageThumbRow;

    fn row_count(&self) -> usize {
        self.page_count.borrow().div_ceil(DETAIL_THUMB_COLS)
    }

    fn row_data(&self, row: usize) -> Option<Self::Data> {
        let total = *self.page_count.borrow();
        let gen_id = *self.book_gen.borrow();
        let target_width = *self.decode_width.borrow();
        let should_decode = self
            .visible_rows
            .borrow()
            .is_some_and(|(start, end)| row >= start && row <= end);
        let start = row * DETAIL_THUMB_COLS;
        if start >= total {
            return None;
        }

        let build_slot = |offset: usize| -> PageThumbSlot {
            let idx = start + offset;
            if idx >= total {
                return empty_thumb_slot();
            }
            let thumb = if let Some(img) = self.decoded.borrow().get(&idx) {
                img.clone()
            } else {
                if should_decode && self.in_flight.borrow_mut().insert(idx) {
                    let _ = self.tx.try_send(DetailThumbRequest::DecodePage {
                        book_gen: gen_id,
                        page_index: idx,
                        target_width,
                    });
                }
                Image::default()
            };
            PageThumbSlot {
                valid: true,
                page_index: idx as i32,
                page_label: format!("P.{}", idx + 1).into(),
                thumb,
            }
        };

        Some(PageThumbRow {
            row_index: row as i32,
            s0: build_slot(0),
            s1: build_slot(1),
            s2: build_slot(2),
            s3: build_slot(3),
            s4: build_slot(4),
            s5: build_slot(5),
        })
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}

// ── Vertical Strip Reader Virtualized Model ──────────────────────────────────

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
        if *guard != active {
            *guard = active;
            drop(guard);
            self.in_flight.borrow_mut().clear();
            if active {
                self.seed_aspects_from_cache();
            }
            self.notify.reset();
        }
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

    fn seed_aspects_from_cache(&self) {
        let count = *self.page_count.borrow();
        if count == 0 {
            return;
        }
        let cache = self
            .page_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner());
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
        if *guard != config_hash {
            *guard = config_hash;
            drop(guard);
            self.in_flight.borrow_mut().clear();
            if *self.active.borrow() {
                let count = *self.page_count.borrow();
                for i in 0..count {
                    self.notify.row_changed(i);
                }
            }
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
        let count = *self.page_count.borrow();
        if page_index >= count {
            return false;
        }

        let new_aspect = self
            .page_cache
            .lock()
            .ok()
            .and_then(|c| c.peek_render_key(page_index))
            .and_then(|key| extract_aspect_from_key(&key));

        let mut aspect_changed = false;
        if let Some(ar) = new_aspect {
            let mut ratios = self.aspect_ratios.borrow_mut();
            if let Some(slot) = ratios.get_mut(page_index)
                && (*slot - ar).abs() > 1e-4
            {
                *slot = ar;
                aspect_changed = true;
            }
        }

        if *self.active.borrow() {
            self.notify.row_changed(page_index);
        }
        aspect_changed
    }

    #[allow(dead_code)]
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

        if let Some((img, key)) = cached {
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
            if expected_hash != 0
                && key.config_hash != expected_hash
                && self.should_request_row(row)
                && self.in_flight.borrow_mut().insert(row)
                && let Some(req) = self.request_page.borrow().as_ref()
            {
                req(row);
            }
            Some(StripPageItem {
                page_index: row as i32,
                img: decoded_to_slint_image(&img),
                aspect_ratio: aspect,
            })
        } else {
            let stored_aspect = self
                .aspect_ratios
                .borrow()
                .get(row)
                .copied()
                .unwrap_or(DEFAULT_STRIP_ASPECT_RATIO);
            if self.should_request_row(row)
                && self.in_flight.borrow_mut().insert(row)
                && let Some(req) = self.request_page.borrow().as_ref()
            {
                req(row);
            }
            Some(StripPageItem {
                page_index: row as i32,
                img: Image::default(),
                aspect_ratio: stored_aspect,
            })
        }
    }

    fn model_tracker(&self) -> &dyn ModelTracker {
        &self.notify
    }

    fn as_any(&self) -> &dyn std::any::Any {
        self
    }
}
