//! Pure `std::thread` + `crossbeam-channel` background workers (zero `tokio`).
//!
//! - `spawn_thumb_worker`: decodes cover WebP thumbnails into `ThumbCache`
//! - `spawn_detail_thumb_worker`: lazily decodes visible page thumbnails for View B
//! - `spawn_reader_worker`: owns active `BookContainer` + `PageCache` + generation cancellation

use crossbeam_channel::{Receiver, Sender, bounded, unbounded};
use doujinvault_core::archive::{BookContainer, PagePayload, open_book};
use doujinvault_core::cache::{
    DETAIL_COVER_MAX_WIDTH, DETAIL_COVER_MIN_WIDTH, DETAIL_PAGE_THUMB_MAX_WIDTH,
    DETAIL_PAGE_THUMB_MIN_WIDTH, DecodedImage, GRID_THUMB_MAX_WIDTH, GRID_THUMB_MIN_WIDTH,
    GenerationCounter, PageCache, PageRenderKey, ReaderRenderConfig, ThumbCache,
    compute_reader_page_layout, decode_and_prescale, decode_raw_rgba,
    plan_preload_indices_with_ahead, render_page_from_raw,
};
use doujinvault_core::model::{BookFormat, ViewMode};
use doujinvault_core::reader_nav::should_show_double_spread;
use std::collections::HashMap;
use std::path::PathBuf;
use std::sync::{Arc, Mutex};

const MAX_RAW_SOURCE_BYTES: usize = 64 * 1024 * 1024;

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
    std::thread::Builder::new()
        .name("dv-thumb-worker".to_string())
        .spawn(move || {
            for req in rx {
                let full_path = thumbs_dir.join(&req.thumb_rel_path);
                let Ok(bytes) = std::fs::read(&full_path) else {
                    continue;
                };
                let target_w = req
                    .target_width
                    .clamp(GRID_THUMB_MIN_WIDTH, GRID_THUMB_MAX_WIDTH);
                if let Ok(decoded) = decode_and_prescale(PagePayload::Encoded(bytes), target_w) {
                    if let Ok(mut cache) = thumb_cache.lock() {
                        cache.insert(req.book_id, decoded);
                    }
                    on_ready(req.book_id);
                }
            }
        })
        .expect("spawn thumb worker");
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

pub fn spawn_detail_thumb_worker<F>(on_event: F) -> Sender<DetailThumbRequest>
where
    F: Fn(DetailThumbEvent) + Send + 'static,
{
    let (tx, rx) = unbounded::<DetailThumbRequest>();
    std::thread::Builder::new()
        .name("dv-detail-thumb-worker".to_string())
        .spawn(move || {
            let mut active_gen = 0u64;
            let mut container: Option<Box<dyn BookContainer>> = None;

            for req in rx {
                match req {
                    DetailThumbRequest::OpenBook { book_gen, path } => {
                        active_gen = book_gen;
                        container = open_book(&path).ok();
                    }
                    DetailThumbRequest::CloseBook => {
                        active_gen = 0;
                        container = None;
                    }
                    DetailThumbRequest::DecodeCover {
                        book_gen,
                        target_width,
                    } => {
                        if book_gen != active_gen {
                            continue;
                        }
                        let Some(book) = container.as_mut() else {
                            continue;
                        };
                        let w = target_width.clamp(DETAIL_COVER_MIN_WIDTH, DETAIL_COVER_MAX_WIDTH);
                        if let Ok(payload) = book.cover_payload(w)
                            && let Ok(decoded) = decode_and_prescale(payload, w)
                        {
                            on_event(DetailThumbEvent::CoverReady {
                                book_gen,
                                image: decoded,
                            });
                        }
                    }
                    DetailThumbRequest::DecodePage {
                        book_gen,
                        page_index,
                        target_width,
                    } => {
                        if book_gen != active_gen {
                            continue;
                        }
                        let Some(book) = container.as_mut() else {
                            continue;
                        };
                        let w = target_width
                            .clamp(DETAIL_PAGE_THUMB_MIN_WIDTH, DETAIL_PAGE_THUMB_MAX_WIDTH);
                        if let Ok(payload) = book.load_page(page_index, w, 0)
                            && let Ok(decoded) = decode_and_prescale(payload, w)
                        {
                            on_event(DetailThumbEvent::PageReady {
                                book_gen,
                                page_index,
                                image: decoded,
                            });
                        }
                    }
                }
            }
        })
        .expect("spawn detail thumb worker");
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

pub fn spawn_reader_worker<F>(
    page_cache: Arc<Mutex<PageCache>>,
    gen_counter: Arc<GenerationCounter>,
    on_event: F,
) -> Sender<ReaderCommand>
where
    F: Fn(ReaderEvent) + Send + 'static,
{
    let (tx, rx): (Sender<ReaderCommand>, Receiver<ReaderCommand>) = unbounded();
    std::thread::Builder::new()
        .name("dv-reader-worker".to_string())
        .spawn(move || {
            let mut active_book: Option<Box<dyn BookContainer>> = None;
            let mut raw_sources: HashMap<usize, DecodedImage> = HashMap::new();

            for cmd in rx {
                match cmd {
                    ReaderCommand::CloseBook => {
                        active_book = None;
                        raw_sources.clear();
                        raw_sources.shrink_to_fit();
                        if let Ok(mut cache) = page_cache.lock() {
                            cache.clear();
                        }
                    }
                    ReaderCommand::UpdateCacheCap {
                        max_bytes,
                        pinned_page,
                    } => {
                        if let Ok(mut cache) = page_cache.lock() {
                            cache.set_max_bytes(max_bytes, pinned_page);
                        }
                    }
                    ReaderCommand::OpenBook {
                        book_id,
                        path,
                        start_page,
                        render_config,
                        preload_ahead,
                        gen_id,
                    } => {
                        active_book = None;
                        raw_sources.clear();
                        if let Ok(mut cache) = page_cache.lock() {
                            cache.clear();
                        }
                        if !gen_counter.is_current(gen_id) {
                            continue;
                        }
                        match open_book(&path) {
                            Ok(mut book) => {
                                let count = book.page_count();
                                let badge = book.format().display_badge();
                                let clamped_start = start_page.min(count.saturating_sub(1));
                                on_event(ReaderEvent::BookOpened {
                                    book_id,
                                    page_count: count,
                                    format_badge: badge,
                                });
                                let plan = plan_preload_indices_with_ahead(
                                    clamped_start,
                                    count,
                                    preload_ahead,
                                );
                                decode_plan(
                                    &mut *book,
                                    &mut raw_sources,
                                    clamped_start,
                                    &plan,
                                    render_config,
                                    None,
                                    gen_id,
                                    &page_cache,
                                    &gen_counter,
                                    &on_event,
                                );
                                active_book = Some(book);
                            }
                            Err(e) => {
                                on_event(ReaderEvent::Error(e.to_string()));
                            }
                        }
                    }
                    ReaderCommand::LoadPages {
                        pinned_page,
                        plan,
                        render_config,
                        force_solo_page,
                        gen_id,
                    } => {
                        let Some(book) = active_book.as_mut() else {
                            continue;
                        };
                        decode_plan(
                            &mut **book,
                            &mut raw_sources,
                            pinned_page,
                            &plan,
                            render_config,
                            force_solo_page,
                            gen_id,
                            &page_cache,
                            &gen_counter,
                            &on_event,
                        );
                    }
                }
            }
        })
        .expect("spawn reader worker");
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
    if config.double_page_single_cover && page_index == 0 {
        return false;
    }
    if page_index == pinned_page + 1
        && force_solo_page != Some(pinned_page)
        && should_show_double_spread(
            pinned_page,
            page_count,
            false,
            config.double_page_single_cover,
        )
    {
        return true;
    }
    if should_show_double_spread(
        page_index,
        page_count,
        false,
        config.double_page_single_cover,
    ) {
        return true;
    }
    // Check if `page_index` is the trailing partner of the previous page in standard pairing
    if config.double_page_single_cover {
        page_index >= 2 && page_index.is_multiple_of(2)
    } else {
        !page_index.is_multiple_of(2)
    }
}

#[allow(clippy::too_many_arguments)]
fn decode_plan<F>(
    book: &mut dyn BookContainer,
    raw_sources: &mut HashMap<usize, DecodedImage>,
    pinned_page: usize,
    plan: &[usize],
    render_config: ReaderRenderConfig,
    force_solo_page: Option<usize>,
    gen_id: u64,
    page_cache: &Arc<Mutex<PageCache>>,
    gen_counter: &Arc<GenerationCounter>,
    on_event: &F,
) where
    F: Fn(ReaderEvent),
{
    let page_count = book.page_count();
    let is_pdf = book.format() == BookFormat::Pdf;
    let config_hash = render_config.signature_hash();
    let max_page_bytes = page_cache
        .lock()
        .map(|c| (c.max_bytes() / 3).max(1))
        .unwrap_or(64 * 1024 * 1024);

    // Keep raw decoded source images strictly bounded to the active page (+ partner)
    // so live resize/zoom/filter re-renders avoid archive I/O without memory bloat.
    raw_sources.retain(|&idx, _| idx == pinned_page || idx == pinned_page + 1);

    for &page_index in plan {
        if !gen_counter.is_current(gen_id) {
            return;
        }
        let expected_double_opt = if render_config.view_mode != ViewMode::DoublePageRtl
            || force_solo_page == Some(page_index)
        {
            Some(false)
        } else {
            None
        };
        let already_cached = page_cache
            .lock()
            .map(|c| c.contains_matching_config(page_index, config_hash, expected_double_opt))
            .unwrap_or(false);
        if already_cached {
            if page_index == pinned_page
                || (render_config.view_mode == ViewMode::DoublePageRtl
                    && page_index == pinned_page + 1)
            {
                on_event(ReaderEvent::PageReady { page_index, gen_id });
            }
            continue;
        }

        let raw = if !is_pdf
            && let Some(cached_raw) = raw_sources.get(&page_index)
        {
            cached_raw.clone()
        } else {
            let predicted_double = resolve_page_double_spread(
                page_index,
                pinned_page,
                page_count,
                false,
                render_config,
                force_solo_page,
            );
            let (hint_w, hint_h) = render_config.pdf_render_hint(predicted_double);
            let Ok(payload) = book.load_page(page_index, hint_w, hint_h) else {
                continue;
            };
            if !gen_counter.is_current(gen_id) {
                return;
            }
            let Ok(decoded_raw) = decode_raw_rgba(payload) else {
                continue;
            };
            if !is_pdf
                && (page_index == pinned_page || page_index == pinned_page + 1)
                && decoded_raw.byte_size() <= MAX_RAW_SOURCE_BYTES
            {
                raw_sources.insert(page_index, decoded_raw.clone());
            }
            decoded_raw
        };

        if !gen_counter.is_current(gen_id) {
            return;
        }

        let is_double_spread = resolve_page_double_spread(
            page_index,
            pinned_page,
            page_count,
            raw.is_wide_spread(),
            render_config,
            force_solo_page,
        );
        let layout = compute_reader_page_layout(
            raw.width,
            raw.height,
            render_config.viewport_w as f32,
            render_config.viewport_h as f32,
            render_config.dpi_scale(),
            render_config.view_mode,
            render_config.zoom(),
            is_double_spread,
        );

        let Ok(rendered) = render_page_from_raw(
            &raw,
            layout.target_phys_w,
            layout.target_phys_h,
            render_config.filter,
            render_config.upscale_small_pages,
            render_config.sharpen,
            max_page_bytes,
        ) else {
            continue;
        };

        if !gen_counter.is_current(gen_id) {
            return;
        }

        let render_key = PageRenderKey {
            target_width: rendered.width,
            target_height: rendered.height,
            source_width: raw.width,
            source_height: raw.height,
            filter: render_config.filter,
            upscale_small_pages: render_config.upscale_small_pages,
            sharpen: render_config.sharpen,
            is_double_spread,
            config_hash,
        };

        if let Ok(mut cache) = page_cache.lock() {
            cache.insert_with_key(page_index, rendered, render_key, Some(pinned_page));
        }
        on_event(ReaderEvent::PageReady { page_index, gen_id });
    }
}
