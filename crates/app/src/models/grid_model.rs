//! Virtualized library grid row model supporting 20,000+ books with O(1) lookup.

use super::decoded_to_slint_image;
use crate::workers::ThumbRequest;
use crate::{BookCardData, GridRowData};
use crossbeam_channel::Sender;
use doujinvault_core::cache::ThumbCache;
use doujinvault_core::model::{BookSummary, TitleDisplayMode};
use slint::{Image, Model, ModelNotify, ModelTracker};
use std::cell::RefCell;
use std::collections::{HashMap, HashSet};
use std::rc::Rc;
use std::sync::{Arc, Mutex};

fn empty_card() -> BookCardData {
    BookCardData {
        valid: false,
        id: -1,
        title: slint::SharedString::new(),
        format_badge: slint::SharedString::new(),
        language_badge: slint::SharedString::new(),
        page_count: 0,
        last_read_page: 0,
        rating: 0,
        progress_ratio: 0.0,
        is_favorited: false,
        selected: false,
        cover: Image::default(),
    }
}

/// Custom virtualized row-projection `slint::Model` for responsive 3..=7 column grids.
///
/// Only visible rows queried by Slint's `ListView` trigger background WebP decoding,
/// keeping memory constant even with 20,000+ books.
pub struct BookGridRowModel {
    books: RefCell<Vec<BookSummary>>,
    book_index: RefCell<HashMap<i64, usize>>,
    columns: RefCell<usize>,
    decode_width: RefCell<u32>,
    title_mode: RefCell<TitleDisplayMode>,
    thumb_cache: Arc<Mutex<ThumbCache>>,
    in_flight: RefCell<HashSet<i64>>,
    selected_ids: RefCell<HashSet<i64>>,
    thumb_tx: Sender<ThumbRequest>,
    notify: ModelNotify,
}

impl BookGridRowModel {
    pub fn new(thumb_cache: Arc<Mutex<ThumbCache>>, thumb_tx: Sender<ThumbRequest>) -> Rc<Self> {
        Rc::new(Self {
            books: RefCell::new(Vec::new()),
            book_index: RefCell::new(HashMap::new()),
            columns: RefCell::new(5),
            decode_width: RefCell::new(320),
            title_mode: RefCell::new(TitleDisplayMode::default()),
            thumb_cache,
            in_flight: RefCell::new(HashSet::new()),
            selected_ids: RefCell::new(HashSet::new()),
            thumb_tx,
            notify: ModelNotify::default(),
        })
    }

    pub fn set_books(&self, new_books: Vec<BookSummary>) {
        let mut index = HashMap::with_capacity(new_books.len());
        for (pos, book) in new_books.iter().enumerate() {
            index.insert(book.id, pos);
        }
        *self.books.borrow_mut() = new_books;
        *self.book_index.borrow_mut() = index;
        self.in_flight.borrow_mut().clear();
        self.notify.reset();
    }

    pub fn set_columns(&self, cols: usize) {
        let clamped = cols.clamp(3, 7);
        let mut guard = self.columns.borrow_mut();
        if *guard == clamped {
            return;
        }
        *guard = clamped;
        drop(guard);
        self.notify.reset();
    }

    pub fn set_decode_width(&self, target_width: u32) {
        let clamped = target_width.clamp(220, 720);
        let prev = *self.decode_width.borrow();
        if prev.abs_diff(clamped) < 24 {
            return;
        }
        *self.decode_width.borrow_mut() = clamped;
        self.thumb_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.in_flight.borrow_mut().clear();
        self.notify.reset();
    }

    pub fn set_title_mode(&self, mode: TitleDisplayMode) {
        let mut guard = self.title_mode.borrow_mut();
        if *guard == mode {
            return;
        }
        *guard = mode;
        drop(guard);
        self.notify.reset();
    }

    pub fn invalidate_thumbs(&self) {
        self.thumb_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
        self.in_flight.borrow_mut().clear();
        self.notify.reset();
    }

    pub fn columns(&self) -> usize {
        *self.columns.borrow()
    }

    fn mutate_book_field(&self, book_id: i64, apply: impl FnOnce(&mut BookSummary)) {
        let Some(&pos) = self.book_index.borrow().get(&book_id) else {
            return;
        };
        let mut books = self.books.borrow_mut();
        let Some(book) = books.get_mut(pos) else {
            return;
        };
        apply(book);
        let row = pos / self.columns();
        drop(books);
        self.notify.row_changed(row);
    }

    pub fn update_favorite(&self, book_id: i64, is_fav: bool) {
        self.mutate_book_field(book_id, |b| b.is_favorited = is_fav);
    }

    pub fn update_rating(&self, book_id: i64, rating: u8) {
        self.mutate_book_field(book_id, |b| b.rating = rating);
    }

    pub fn update_read_progress(&self, book_id: i64, last_read_page: u32) {
        self.mutate_book_field(book_id, |b| b.last_read_page = last_read_page);
    }

    pub fn update_thumb_rel_path(&self, book_id: i64, thumb_rel_path: String) {
        self.thumb_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(book_id);
        self.in_flight.borrow_mut().remove(&book_id);
        self.mutate_book_field(book_id, |b| b.thumb_rel_path = thumb_rel_path);
    }

    pub fn set_selected_ids(&self, selected: &HashSet<i64>) {
        *self.selected_ids.borrow_mut() = selected.clone();
        self.notify.reset();
    }

    pub fn visible_book_ids(&self) -> Vec<i64> {
        self.books.borrow().iter().map(|b| b.id).collect()
    }

    pub fn book_display_title(&self, book_id: i64) -> Option<String> {
        let pos = *self.book_index.borrow().get(&book_id)?;
        let books = self.books.borrow();
        let mode = *self.title_mode.borrow();
        books.get(pos).map(|b| b.display_title(mode).to_string())
    }

    pub fn book_ids_in_range(&self, a: i64, b: i64) -> Vec<i64> {
        let index = self.book_index.borrow();
        let (Some(&pos_a), Some(&pos_b)) = (index.get(&a), index.get(&b)) else {
            return vec![b];
        };
        let (start, end) = if pos_a <= pos_b {
            (pos_a, pos_b)
        } else {
            (pos_b, pos_a)
        };
        let books = self.books.borrow();
        books
            .get(start..=end)
            .map(|slice| slice.iter().map(|item| item.id).collect())
            .unwrap_or_else(|| vec![b])
    }

    pub fn adjacent_book_ids(&self, book_id: i64) -> (Option<i64>, Option<i64>) {
        let Some(&pos) = self.book_index.borrow().get(&book_id) else {
            return (None, None);
        };
        let books = self.books.borrow();
        let prev = pos.checked_sub(1).and_then(|i| books.get(i)).map(|b| b.id);
        let next = books.get(pos + 1).map(|b| b.id);
        (prev, next)
    }

    pub fn on_thumb_ready(&self, book_id: i64) {
        self.in_flight.borrow_mut().remove(&book_id);
        let Some(&pos) = self.book_index.borrow().get(&book_id) else {
            return;
        };
        let row = pos / self.columns();
        self.notify.row_changed(row);
    }

    fn request_cover_decode(&self, book: &BookSummary, target_width: u32) {
        if book.thumb_rel_path.is_empty() || !self.in_flight.borrow_mut().insert(book.id) {
            return;
        }
        let req = ThumbRequest {
            book_id: book.id,
            thumb_rel_path: book.thumb_rel_path.clone(),
            target_width,
        };
        if self.thumb_tx.try_send(req).is_err() {
            self.in_flight.borrow_mut().remove(&book.id);
        }
    }

    fn build_card(&self, book: &BookSummary) -> BookCardData {
        let target_width = *self.decode_width.borrow();
        // Release the mutex before copying RGBA bytes into Slint's pixel buffer.
        let cached = self
            .thumb_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(book.id);
        let cover = match cached {
            Some(decoded) => decoded_to_slint_image(&decoded),
            None => {
                self.request_cover_decode(book, target_width);
                Image::default()
            }
        };

        let progress_ratio = if book.last_read_page > 0 && book.page_count > 0 {
            ((book.last_read_page + 1) as f32 / book.page_count as f32).clamp(0.0, 1.0)
        } else {
            0.0
        };

        let display_title = book.display_title(*self.title_mode.borrow());

        BookCardData {
            valid: true,
            id: book.id as i32,
            title: display_title.into(),
            format_badge: book.file_format.display_badge().into(),
            language_badge: book.language_badge.clone().into(),
            page_count: book.page_count as i32,
            last_read_page: book.last_read_page as i32,
            rating: book.rating as i32,
            progress_ratio,
            is_favorited: book.is_favorited,
            selected: self.selected_ids.borrow().contains(&book.id),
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
