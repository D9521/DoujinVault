//! Detail-view lazy page thumbnail strip model with dual count + byte LRU cap.

use super::decoded_to_slint_image;
use crate::workers::DetailThumbRequest;
use crate::{PageThumbRow, PageThumbSlot};
use crossbeam_channel::Sender;
use doujinvault_core::cache::DecodedImage;
use doujinvault_core::reader_nav::compute_detail_thumb_visible_rows;
use slint::{Image, Model, ModelNotify, ModelTracker};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet, VecDeque};
use std::rc::Rc;

const DETAIL_THUMB_COLS: usize = 6;
const MAX_DECODED_DETAIL_THUMBS: usize = 96;
const MAX_DETAIL_THUMB_BYTES: usize = 64 * 1024 * 1024;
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
    decoded: RefCell<HashMap<usize, (Image, usize)>>,
    decoded_bytes: RefCell<usize>,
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
            decoded_bytes: RefCell::new(0),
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
        *self.decoded_bytes.borrow_mut() = 0;
        self.lru_order.borrow_mut().clear();
        self.in_flight.borrow_mut().clear();
        self.notify.reset();
    }

    pub fn clear(&self) {
        self.reset(0, 0);
    }

    fn enqueue_page_decode(&self, book_gen: u64, page_index: usize, target_width: u32) {
        if !self.in_flight.borrow_mut().insert(page_index) {
            return;
        }
        let req = DetailThumbRequest::DecodePage {
            book_gen,
            page_index,
            target_width,
        };
        if self.tx.try_send(req).is_err() {
            self.in_flight.borrow_mut().remove(&page_index);
        }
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

        for row in start..=end {
            let row_start = row * DETAIL_THUMB_COLS;
            let row_end = (row_start + DETAIL_THUMB_COLS).min(total);
            for idx in row_start..row_end {
                if !self.decoded.borrow().contains_key(&idx) {
                    self.enqueue_page_decode(gen_id, idx, target_width);
                }
            }
        }
    }

    pub fn on_page_thumb_ready(&self, book_gen: u64, page_index: usize, img: DecodedImage) {
        if *self.book_gen.borrow() != book_gen {
            return;
        }
        self.in_flight.borrow_mut().remove(&page_index);
        let entry_bytes = img.byte_size();
        let slint_img = decoded_to_slint_image(&img);

        let evicted_rows = self.insert_with_budget(page_index, slint_img, entry_bytes);
        let ready_row = page_index / DETAIL_THUMB_COLS;
        self.notify.row_changed(ready_row);
        for ev_row in evicted_rows {
            if ev_row != ready_row {
                self.notify.row_changed(ev_row);
            }
        }
    }

    fn insert_with_budget(&self, page_index: usize, img: Image, entry_bytes: usize) -> Vec<usize> {
        let mut decoded = self.decoded.borrow_mut();
        let mut total_bytes = self.decoded_bytes.borrow_mut();
        let mut order = self.lru_order.borrow_mut();
        let mut evicted_rows = Vec::new();

        if let Some((_, prev_bytes)) = decoded.remove(&page_index) {
            *total_bytes = total_bytes.saturating_sub(prev_bytes);
            order.retain(|&idx| idx != page_index);
        }

        while (decoded.len() >= MAX_DECODED_DETAIL_THUMBS
            || total_bytes.saturating_add(entry_bytes) > MAX_DETAIL_THUMB_BYTES)
            && let Some(oldest) = order.pop_front()
        {
            if let Some((_, old_bytes)) = decoded.remove(&oldest) {
                *total_bytes = total_bytes.saturating_sub(old_bytes);
                let row = oldest / DETAIL_THUMB_COLS;
                if !evicted_rows.contains(&row) {
                    evicted_rows.push(row);
                }
            }
        }

        decoded.insert(page_index, (img, entry_bytes));
        *total_bytes = total_bytes.saturating_add(entry_bytes);
        order.push_back(page_index);
        evicted_rows
    }
}

impl Model for DetailThumbRowModel {
    type Data = PageThumbRow;

    fn row_count(&self) -> usize {
        self.page_count.borrow().div_ceil(DETAIL_THUMB_COLS)
    }

    fn row_data(&self, row: usize) -> Option<Self::Data> {
        let total = *self.page_count.borrow();
        let start = row.checked_mul(DETAIL_THUMB_COLS)?;
        if start >= total {
            return None;
        }
        let gen_id = *self.book_gen.borrow();
        let target_width = *self.decode_width.borrow();
        let should_decode = self
            .visible_rows
            .borrow()
            .is_some_and(|(s, e)| row >= s && row <= e);

        let build_slot = |offset: usize| -> PageThumbSlot {
            let idx = start + offset;
            if idx >= total {
                return empty_thumb_slot();
            }
            let thumb = match self.decoded.borrow().get(&idx) {
                Some((img, _)) => img.clone(),
                None => {
                    if should_decode {
                        self.enqueue_page_decode(gen_id, idx, target_width);
                    }
                    Image::default()
                }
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
