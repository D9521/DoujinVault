//! Pure `std::thread` + `crossbeam-channel` background workers (zero `tokio`).
//!
//! - `spawn_thumb_worker`: decodes cover WebP thumbnails into `ThumbCache`
//! - `spawn_detail_thumb_worker`: lazily decodes visible page thumbnails for View B
//! - `spawn_reader_worker`: owns active `BookContainer` + `PageCache` + generation cancellation

use crossbeam_channel::{Sender, bounded};
use doujinvault_core::archive::{BookContainer, PagePayload, open_book};
use doujinvault_core::cache::{
    DETAIL_COVER_MAX_WIDTH, DETAIL_COVER_MIN_WIDTH, DETAIL_PAGE_THUMB_MAX_WIDTH,
    DETAIL_PAGE_THUMB_MIN_WIDTH, DecodedImage, GRID_THUMB_MAX_WIDTH, GRID_THUMB_MIN_WIDTH,
    GenerationCounter, PageCache, PageRenderKey, ReaderRenderConfig, ThumbCache,
    compute_reader_page_layout_with_strip_width, decode_and_prescale, decode_raw_rgba,
    plan_preload_indices_with_ahead, render_page_from_raw,
};
use doujinvault_core::model::{BookFormat, ViewMode};
use doujinvault_core::reader_nav::should_show_double_spread_with_offset;
use std::collections::HashMap;
use std::io::Read;
use std::path::{Component, Path, PathBuf};
use std::sync::{Arc, Mutex};

const MAX_RAW_SOURCE_BYTES: usize = 64 * 1024 * 1024;
const MAX_THUMB_FILE_BYTES: u64 = 16 * 1024 * 1024;
const DETAIL_THUMB_QUEUE_CAPACITY: usize = 128;
const READER_QUEUE_CAPACITY: usize = 64;

/// Resolve a thumbnail relative path safely under `thumbs_dir`, rejecting traversal or absolute paths.
pub fn resolve_safe_thumb_path(thumbs_dir: &Path, rel_path: &str) -> Option<PathBuf> {
    let trimmed = rel_path.trim();
    if trimmed.is_empty() {
        return None;
    }
    let rel = Path::new(trimmed);
    if rel.is_absolute() {
        return None;
    }
    let mut joined = thumbs_dir.to_path_buf();
    let mut has_normal = false;
    for comp in rel.components() {
        match comp {
            Component::Normal(seg) => {
                joined.push(seg);
                has_normal = true;
            }
            _ => return None,
        }
    }
    has_normal.then_some(joined)
}

/// Read a thumbnail file with a hard byte ceiling to avoid unbounded memory reads.
pub fn read_bounded_thumb_bytes(thumbs_dir: &Path, rel_path: &str) -> Option<Vec<u8>> {
    let full_path = resolve_safe_thumb_path(thumbs_dir, rel_path)?;
    let meta = std::fs::metadata(&full_path).ok()?;
    if !meta.is_file() || meta.len() > MAX_THUMB_FILE_BYTES {
        return None;
    }
    let file = std::fs::File::open(&full_path).ok()?;
    let mut bytes = Vec::with_capacity((meta.len() as usize).min(256 * 1024));
    file.take(MAX_THUMB_FILE_BYTES + 1)
        .read_to_end(&mut bytes)
        .ok()?;
    if bytes.len() as u64 > MAX_THUMB_FILE_BYTES {
        return None;
    }
    Some(bytes)
}

// ── Library Cover Thumbnail Worker ───────────────────────────────────────────

#[derive(Debug)]
pub struct ThumbRequest {
    pub book_id: i64,
    pub thumb_rel_path: String,
    pub target_width: u32,
}

pub fn spawn_thumb_worker<F>(
    thumbs_dir: PathBuf,
    thumb_cache: Arc<Mutex<ThumbCache>>,
    on_ready: F,
) -> Sender<ThumbRequest>
where
    F: Fn(i64) + Send + 'static,
{
    let (tx, rx) = bounded::<ThumbRequest>(256);
    if let Err(err) = std::thread::Builder::new()
        .name("dv-thumb-worker".to_string())
        .spawn(move || {
            for req in rx {
                let Some(bytes) = read_bounded_thumb_bytes(&thumbs_dir, &req.thumb_rel_path) else {
                    continue;
                };
                let target_w = req
                    .target_width
                    .clamp(GRID_THUMB_MIN_WIDTH, GRID_THUMB_MAX_WIDTH);
                let Ok(decoded) = decode_and_prescale(PagePayload::Encoded(bytes), target_w) else {
                    continue;
                };
                thumb_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(req.book_id, decoded);
                on_ready(req.book_id);
            }
        })
    {
        eprintln!("[dv-thumb-worker] failed to spawn: {err}");
    }
    tx
}

// ── Detail Page Lazy Thumbnail & HiDPI Cover Worker ──────────────────────────

#[derive(Debug)]
pub enum DetailThumbRequest {
    OpenBook {
        book_gen: u64,
        path: PathBuf,
    },
    DecodeCover {
        book_gen: u64,
        target_width: u32,
    },
    DecodePage {
        book_gen: u64,
        page_index: usize,
        target_width: u32,
    },
    CloseBook,
}

#[derive(Debug)]
pub enum DetailThumbEvent {
    CoverReady {
        book_gen: u64,
        image: DecodedImage,
    },
    PageReady {
        book_gen: u64,
        page_index: usize,
        image: DecodedImage,
    },
}

fn handle_detail_thumb_request<F>(
    req: DetailThumbRequest,
    active_gen: &mut u64,
    container: &mut Option<Box<dyn BookContainer>>,
    on_event: &F,
) where
    F: Fn(DetailThumbEvent),
{
    match req {
        DetailThumbRequest::OpenBook { book_gen, path } => {
            *active_gen = book_gen;
            *container = open_book(&path).ok();
        }
        DetailThumbRequest::CloseBook => {
            *active_gen = 0;
            *container = None;
        }
        DetailThumbRequest::DecodeCover {
            book_gen,
            target_width,
        } => {
            let Some(book) = container.as_mut().filter(|_| book_gen == *active_gen) else {
                return;
            };
            let w = target_width.clamp(DETAIL_COVER_MIN_WIDTH, DETAIL_COVER_MAX_WIDTH);
            let Ok(payload) = book.cover_payload(w) else {
                return;
            };
            if let Ok(image) = decode_and_prescale(payload, w) {
                on_event(DetailThumbEvent::CoverReady { book_gen, image });
            }
        }
        DetailThumbRequest::DecodePage {
            book_gen,
            page_index,
            target_width,
        } => {
            let Some(book) = container.as_mut().filter(|_| book_gen == *active_gen) else {
                return;
            };
            let w = target_width.clamp(DETAIL_PAGE_THUMB_MIN_WIDTH, DETAIL_PAGE_THUMB_MAX_WIDTH);
            let Ok(payload) = book.load_page(page_index, w, 0) else {
                return;
            };
            if let Ok(image) = decode_and_prescale(payload, w) {
                on_event(DetailThumbEvent::PageReady {
                    book_gen,
                    page_index,
                    image,
                });
            }
        }
    }
}

pub fn spawn_detail_thumb_worker<F>(on_event: F) -> Sender<DetailThumbRequest>
where
    F: Fn(DetailThumbEvent) + Send + 'static,
{
    let (tx, rx) = bounded::<DetailThumbRequest>(DETAIL_THUMB_QUEUE_CAPACITY);
    if let Err(err) = std::thread::Builder::new()
        .name("dv-detail-thumb-worker".to_string())
        .spawn(move || {
            let mut active_gen = 0u64;
            let mut container: Option<Box<dyn BookContainer>> = None;
            for req in rx {
                handle_detail_thumb_request(req, &mut active_gen, &mut container, &on_event);
            }
        })
    {
        eprintln!("[dv-detail-thumb-worker] failed to spawn: {err}");
    }
    tx
}

// ── Active Reader Worker (with Generation Cancellation & N+1, N+2, N-1 Preload) ──

#[derive(Debug)]
pub enum ReaderCommand {
    OpenBook {
        book_id: i64,
        path: PathBuf,
        start_page: usize,
        render_config: ReaderRenderConfig,
        preload_ahead: usize,
        gen_id: u64,
    },
    LoadPages {
        pinned_page: usize,
        plan: Vec<usize>,
        render_config: ReaderRenderConfig,
        force_solo_page: Option<usize>,
        gen_id: u64,
    },
    UpdateCacheCap {
        max_bytes: usize,
        pinned_page: Option<usize>,
    },
    CloseBook,
}

#[derive(Debug)]
pub enum ReaderEvent {
    BookOpened {
        book_id: i64,
        page_count: usize,
        format_badge: &'static str,
    },
    PageReady {
        page_index: usize,
        gen_id: u64,
    },
    Error(String),
}

struct ReaderWorkerState<'a, F> {
    active_book: Option<Box<dyn BookContainer>>,
    raw_sources: HashMap<usize, DecodedImage>,
    page_cache: &'a Arc<Mutex<PageCache>>,
    gen_counter: &'a Arc<GenerationCounter>,
    on_event: &'a F,
}

struct DecodePlanParams {
    pinned_page: usize,
    render_config: ReaderRenderConfig,
    force_solo_page: Option<usize>,
    gen_id: u64,
}

impl<F: Fn(ReaderEvent)> ReaderWorkerState<'_, F> {
    fn clear_active(&mut self) {
        self.active_book = None;
        self.raw_sources.clear();
        self.raw_sources.shrink_to_fit();
        self.page_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clear();
    }

    fn handle_command(&mut self, cmd: ReaderCommand) {
        match cmd {
            ReaderCommand::CloseBook => self.clear_active(),
            ReaderCommand::UpdateCacheCap {
                max_bytes,
                pinned_page,
            } => {
                self.page_cache
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .set_max_bytes(max_bytes, pinned_page);
            }
            ReaderCommand::OpenBook {
                book_id,
                path,
                start_page,
                render_config,
                preload_ahead,
                gen_id,
            } => self.handle_open_book(
                book_id,
                &path,
                start_page,
                render_config,
                preload_ahead,
                gen_id,
            ),
            ReaderCommand::LoadPages {
                pinned_page,
                plan,
                render_config,
                force_solo_page,
                gen_id,
            } => {
                let params = DecodePlanParams {
                    pinned_page,
                    render_config,
                    force_solo_page,
                    gen_id,
                };
                self.decode_plan(&plan, &params);
            }
        }
    }

    fn handle_open_book(
        &mut self,
        book_id: i64,
        path: &Path,
        start_page: usize,
        render_config: ReaderRenderConfig,
        preload_ahead: usize,
        gen_id: u64,
    ) {
        self.clear_active();
        if !self.gen_counter.is_current(gen_id) {
            return;
        }
        let book = match open_book(path) {
            Ok(book) => book,
            Err(err) => {
                (self.on_event)(ReaderEvent::Error(err.to_string()));
                return;
            }
        };
        let count = book.page_count();
        let badge = book.format().display_badge();
        let clamped_start = start_page.min(count.saturating_sub(1));
        (self.on_event)(ReaderEvent::BookOpened {
            book_id,
            page_count: count,
            format_badge: badge,
        });
        let plan = plan_preload_indices_with_ahead(clamped_start, count, preload_ahead);
        let params = DecodePlanParams {
            pinned_page: clamped_start,
            render_config,
            force_solo_page: None,
            gen_id,
        };
        self.active_book = Some(book);
        self.decode_plan(&plan, &params);
    }

    fn decode_plan(&mut self, plan: &[usize], params: &DecodePlanParams) {
        let Some(mut book) = self.active_book.take() else {
            return;
        };
        let cache_max = self
            .page_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .max_bytes();
        let max_page_bytes = (cache_max / 3).max(1);
        let max_raw_bytes = MAX_RAW_SOURCE_BYTES.min((cache_max / 4).max(1));

        // Keep raw decoded source images strictly bounded to the active page (+ partner)
        // so live resize/zoom/filter re-renders avoid archive I/O without memory bloat.
        self.raw_sources
            .retain(|&idx, _| idx == params.pinned_page || idx == params.pinned_page + 1);

        for &page_index in plan {
            if !self.gen_counter.is_current(params.gen_id) {
                break;
            }
            self.decode_single_page(
                &mut *book,
                page_index,
                params,
                max_page_bytes,
                max_raw_bytes,
            );
        }
        self.active_book = Some(book);
    }

    fn decode_single_page(
        &mut self,
        book: &mut dyn BookContainer,
        page_index: usize,
        params: &DecodePlanParams,
        max_page_bytes: usize,
        max_raw_bytes: usize,
    ) {
        let config_hash = params.render_config.signature_hash();
        let expected_double_opt = if params.render_config.view_mode != ViewMode::DoublePageRtl
            || params.force_solo_page == Some(page_index)
        {
            Some(false)
        } else {
            None
        };
        let already_cached = self
            .page_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .contains_matching_config(page_index, config_hash, expected_double_opt);
        if already_cached {
            let is_primary = page_index == params.pinned_page
                || (params.render_config.view_mode == ViewMode::DoublePageRtl
                    && page_index == params.pinned_page + 1);
            if is_primary {
                (self.on_event)(ReaderEvent::PageReady {
                    page_index,
                    gen_id: params.gen_id,
                });
            }
            return;
        }

        let Some(raw) = self.load_or_reuse_raw(book, page_index, params, max_raw_bytes) else {
            return;
        };
        if !self.gen_counter.is_current(params.gen_id) {
            return;
        }

        let is_double_spread = resolve_page_double_spread(
            page_index,
            params.pinned_page,
            book.page_count(),
            raw.is_wide_spread(),
            params.render_config,
            params.force_solo_page,
        );
        let layout = compute_reader_page_layout_with_strip_width(
            raw.width,
            raw.height,
            params.render_config.viewport_w as f32,
            params.render_config.viewport_h as f32,
            params.render_config.dpi_scale(),
            params.render_config.view_mode,
            params.render_config.zoom(),
            is_double_spread,
            params.render_config.strip_width_px,
        );
        let Ok(rendered) = render_page_from_raw(
            &raw,
            layout.target_phys_w,
            layout.target_phys_h,
            params.render_config.filter,
            params.render_config.upscale_small_pages,
            params.render_config.sharpen,
            max_page_bytes,
        ) else {
            return;
        };
        if !self.gen_counter.is_current(params.gen_id) {
            return;
        }

        let render_key = PageRenderKey {
            target_width: rendered.width,
            target_height: rendered.height,
            source_width: raw.width,
            source_height: raw.height,
            filter: params.render_config.filter,
            upscale_small_pages: params.render_config.upscale_small_pages,
            sharpen: params.render_config.sharpen,
            is_double_spread,
            config_hash,
        };
        self.page_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .insert_with_key(page_index, rendered, render_key, Some(params.pinned_page));
        (self.on_event)(ReaderEvent::PageReady {
            page_index,
            gen_id: params.gen_id,
        });
    }

    fn load_or_reuse_raw(
        &mut self,
        book: &mut dyn BookContainer,
        page_index: usize,
        params: &DecodePlanParams,
        max_raw_bytes: usize,
    ) -> Option<DecodedImage> {
        let is_pdf = book.format() == BookFormat::Pdf;
        if !is_pdf && let Some(cached_raw) = self.raw_sources.get(&page_index) {
            return Some(cached_raw.clone());
        }
        let predicted_double = resolve_page_double_spread(
            page_index,
            params.pinned_page,
            book.page_count(),
            false,
            params.render_config,
            params.force_solo_page,
        );
        let (hint_w, hint_h) = params.render_config.pdf_render_hint(predicted_double);
        let payload = book.load_page(page_index, hint_w, hint_h).ok()?;
        if !self.gen_counter.is_current(params.gen_id) {
            return None;
        }
        let decoded_raw = decode_raw_rgba(payload).ok()?;
        if !is_pdf
            && (page_index == params.pinned_page || page_index == params.pinned_page + 1)
            && decoded_raw.byte_size() <= max_raw_bytes
        {
            self.raw_sources.insert(page_index, decoded_raw.clone());
        }
        Some(decoded_raw)
    }
}

pub fn spawn_reader_worker<F>(
    page_cache: Arc<Mutex<PageCache>>,
    gen_counter: Arc<GenerationCounter>,
    on_event: F,
) -> Sender<ReaderCommand>
where
    F: Fn(ReaderEvent) + Send + 'static,
{
    let (tx, rx) = bounded::<ReaderCommand>(READER_QUEUE_CAPACITY);
    if let Err(err) = std::thread::Builder::new()
        .name("dv-reader-worker".to_string())
        .spawn(move || {
            let mut state = ReaderWorkerState {
                active_book: None,
                raw_sources: HashMap::new(),
                page_cache: &page_cache,
                gen_counter: &gen_counter,
                on_event: &on_event,
            };
            for cmd in rx {
                state.handle_command(cmd);
            }
        })
    {
        eprintln!("[dv-reader-worker] failed to spawn: {err}");
    }
    tx
}

fn resolve_page_double_spread(
    page_index: usize,
    pinned_page: usize,
    page_count: usize,
    is_wide: bool,
    config: ReaderRenderConfig,
    force_solo_page: Option<usize>,
) -> bool {
    if config.view_mode != ViewMode::DoublePageRtl || is_wide {
        return false;
    }
    if force_solo_page == Some(page_index) {
        return false;
    }
    let solo_prefix =
        usize::from(config.double_page_single_cover) + usize::from(config.double_page_offset != 0);
    if page_index < solo_prefix {
        return false;
    }
    if page_index == pinned_page + 1
        && force_solo_page != Some(pinned_page)
        && should_show_double_spread_with_offset(
            pinned_page,
            page_count,
            false,
            config.double_page_single_cover,
            config.double_page_offset,
        )
    {
        return true;
    }
    if should_show_double_spread_with_offset(
        page_index,
        page_count,
        false,
        config.double_page_single_cover,
        config.double_page_offset,
    ) {
        return true;
    }
    (page_index - solo_prefix) % 2 == 1
}
