//! Image decoding, SIMD prescaling (`fast_image_resize`), and lossy WebP thumbnail generation.

pub mod lru;

pub use lru::{
    DecodedImage, GenerationCounter, PageCache, PageRenderKey, ThumbCache, plan_preload_indices,
    plan_preload_indices_with_ahead,
};

use crate::archive::PagePayload;
use crate::error::CacheError;
use crate::model::{ReaderResizeFilter, ReaderSharpenLevel, ThumbQualityPreset, ViewMode};
use fast_image_resize::images::{Image as FirImage, ImageRef as FirImageRef};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};

pub const DEFAULT_THUMB_WIDTH: u32 = 520;
pub const DEFAULT_THUMB_WEBP_QUALITY: f32 = 88.0;

pub const GRID_THUMB_MIN_WIDTH: u32 = 220;
pub const GRID_THUMB_MAX_WIDTH: u32 = 720;
pub const DETAIL_PAGE_THUMB_MIN_WIDTH: u32 = 220;
pub const DETAIL_PAGE_THUMB_MAX_WIDTH: u32 = 640;
pub const DETAIL_COVER_MIN_WIDTH: u32 = 320;
pub const DETAIL_COVER_MAX_WIDTH: u32 = 960;

/// Maximum edge length (in physical pixels) for 1:1 reader page rendering to bound RAM under extreme zoom.
pub const READER_MAX_RENDER_EDGE: u32 = 6000;
/// Gutter width between the two pages in `ViewMode::DoublePageRtl` (must match `reader.slint`).
pub const DOUBLE_PAGE_GUTTER_PX: f32 = 4.0;
/// Maximum logical width of a strip image in `ViewMode::VerticalStrip` (must match `reader.slint`).
pub const VERTICAL_STRIP_MAX_WIDTH_PX: f32 = 1100.0;

/// Viewport, mode, zoom, DPI, and quality configuration driving 1:1 physical-pixel reader rendering.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub struct ReaderRenderConfig {
    pub viewport_w: u32,
    pub viewport_h: u32,
    /// DPI scale factor encoded in milli-units (e.g. `1.25` -> `1250`).
    pub dpi_milli: u32,
    pub view_mode: ViewMode,
    /// Zoom factor encoded in milli-units (e.g. `1.0` -> `1000`).
    pub zoom_milli: u32,
    pub double_page_single_cover: bool,
    pub filter: ReaderResizeFilter,
    pub upscale_small_pages: bool,
    pub sharpen: ReaderSharpenLevel,
}

impl Default for ReaderRenderConfig {
    fn default() -> Self {
        Self::new(
            1360.0,
            860.0,
            1.0,
            ViewMode::FitWidth,
            1.0,
            true,
            ReaderResizeFilter::Lanczos3,
            true,
            ReaderSharpenLevel::Off,
        )
    }
}

impl ReaderRenderConfig {
    #[allow(clippy::too_many_arguments)]
    pub fn new(
        viewport_w: f32,
        viewport_h: f32,
        dpi_scale: f32,
        view_mode: ViewMode,
        zoom: f32,
        double_page_single_cover: bool,
        filter: ReaderResizeFilter,
        upscale_small_pages: bool,
        sharpen: ReaderSharpenLevel,
    ) -> Self {
        Self {
            viewport_w: viewport_w.max(320.0).round() as u32,
            viewport_h: viewport_h.max(240.0).round() as u32,
            dpi_milli: (dpi_scale.clamp(0.5, 4.0) * 1000.0).round() as u32,
            view_mode,
            zoom_milli: (zoom.clamp(0.25, 4.0) * 1000.0).round() as u32,
            double_page_single_cover,
            filter,
            upscale_small_pages,
            sharpen,
        }
    }

    pub fn dpi_scale(self) -> f32 {
        (self.dpi_milli as f32) / 1000.0
    }

    pub fn zoom(self) -> f32 {
        (self.zoom_milli as f32) / 1000.0
    }

    /// Deterministic 64-bit FNV-1a signature covering viewport, DPI, mode, zoom, and quality settings.
    pub fn signature_hash(self) -> u64 {
        let mut h: u64 = 0xcbf2_9ce4_8422_2325;
        let mix = |hash: &mut u64, v: u64| {
            for b in v.to_le_bytes() {
                *hash ^= u64::from(b);
                *hash = hash.wrapping_mul(0x0000_0100_0000_01b3);
            }
        };
        mix(&mut h, u64::from(self.viewport_w));
        mix(&mut h, u64::from(self.viewport_h));
        mix(&mut h, u64::from(self.dpi_milli));
        mix(
            &mut h,
            match self.view_mode {
                ViewMode::FitWidth => 0,
                ViewMode::FitHeight => 1,
                ViewMode::DoublePageRtl => 2,
                ViewMode::VerticalStrip => 3,
            },
        );
        mix(&mut h, u64::from(self.zoom_milli));
        mix(&mut h, u64::from(self.double_page_single_cover));
        mix(&mut h, self.filter.to_index() as u64);
        mix(&mut h, u64::from(self.upscale_small_pages));
        mix(&mut h, self.sharpen.to_index() as u64);
        h
    }

    /// Compute rasterization hint `(hint_w, hint_h)` for vector containers like PDFium.
    pub fn pdf_render_hint(self, is_double_spread: bool) -> (u32, u32) {
        let vp_w = self.viewport_w as f32;
        let vp_h = self.viewport_h as f32;
        let dpi = self.dpi_scale();
        let z = self.zoom();
        match self.view_mode {
            ViewMode::FitWidth => (
                ((vp_w * z * dpi).round() as u32).clamp(320, READER_MAX_RENDER_EDGE),
                0,
            ),
            ViewMode::FitHeight => (
                ((vp_w * z * dpi).round() as u32).clamp(320, READER_MAX_RENDER_EDGE),
                ((vp_h * z * dpi).round() as u32).clamp(240, READER_MAX_RENDER_EDGE),
            ),
            ViewMode::DoublePageRtl => {
                if is_double_spread {
                    let slot_w = ((vp_w - DOUBLE_PAGE_GUTTER_PX) * 0.5).max(160.0);
                    (
                        ((slot_w * dpi).round() as u32).clamp(160, READER_MAX_RENDER_EDGE),
                        ((vp_h * dpi).round() as u32).clamp(240, READER_MAX_RENDER_EDGE),
                    )
                } else {
                    (
                        ((vp_w * z * dpi).round() as u32).clamp(320, READER_MAX_RENDER_EDGE),
                        ((vp_h * z * dpi).round() as u32).clamp(240, READER_MAX_RENDER_EDGE),
                    )
                }
            }
            ViewMode::VerticalStrip => (
                ((vp_w.min(VERTICAL_STRIP_MAX_WIDTH_PX) * dpi).round() as u32)
                    .clamp(320, READER_MAX_RENDER_EDGE),
                0,
            ),
        }
    }
}

/// Exact logical display dimensions and 1:1 physical pixel target dimensions for a reader page.
#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ReaderPageLayout {
    pub logical_w: f32,
    pub logical_h: f32,
    pub target_phys_w: u32,
    pub target_phys_h: u32,
}

impl ReaderPageLayout {
    /// Physical-pixel-snapped logical display dimensions `(w, h)` for zero-resampling Slint rendering.
    /// When the physical target is not edge-clamped, `snapped_w * dpi == target_phys_w` exactly.
    pub fn snapped_logical_size(self, dpi_scale: f32) -> (f32, f32) {
        let dpi = dpi_scale.clamp(0.5, 4.0);
        let raw_w = (self.logical_w * dpi).max(1.0);
        let raw_h = (self.logical_h * dpi).max(1.0);
        let max_edge = READER_MAX_RENDER_EDGE as f32;
        if raw_w <= max_edge && raw_h <= max_edge {
            (
                (self.target_phys_w as f32) / dpi,
                (self.target_phys_h as f32) / dpi,
            )
        } else {
            (self.logical_w, self.logical_h)
        }
    }
}

/// Compute exact logical display size and 1:1 physical pixel render target for any reader view mode.
///
/// Guarantees that the rendered bitmap matches Slint's physical destination rectangle 1:1
/// across `FitWidth`, `FitHeight`, `DoublePageRtl`, and `VerticalStrip` at any DPI scale.
#[allow(clippy::too_many_arguments)]
pub fn compute_reader_page_layout(
    src_w: u32,
    src_h: u32,
    viewport_logical_w: f32,
    viewport_logical_h: f32,
    dpi_scale: f32,
    view_mode: ViewMode,
    zoom: f32,
    is_double_spread: bool,
) -> ReaderPageLayout {
    let vp_w = viewport_logical_w.max(320.0);
    let vp_h = viewport_logical_h.max(240.0);
    let dpi = dpi_scale.clamp(0.5, 4.0);
    let z = zoom.clamp(0.25, 4.0);
    let aspect = if src_w > 0 && src_h > 0 {
        (src_h as f32) / (src_w as f32)
    } else {
        1.42
    };

    let (logical_w, logical_h) = match view_mode {
        ViewMode::FitWidth => (vp_w * z, vp_w * aspect * z),
        ViewMode::FitHeight => {
            let h = vp_h;
            let w = h / aspect;
            let (base_w, base_h) = if w > vp_w {
                (vp_w, vp_w * aspect)
            } else {
                (w, h)
            };
            (base_w * z, base_h * z)
        }
        ViewMode::DoublePageRtl => {
            if is_double_spread {
                let slot_w = ((vp_w - DOUBLE_PAGE_GUTTER_PX) * 0.5).max(160.0);
                let h = vp_h;
                let w = h / aspect;
                if w > slot_w {
                    (slot_w, slot_w * aspect)
                } else {
                    (w, h)
                }
            } else {
                let h = vp_h;
                let w = h / aspect;
                let (base_w, base_h) = if w > vp_w {
                    (vp_w, vp_w * aspect)
                } else {
                    (w, h)
                };
                (base_w * z, base_h * z)
            }
        }
        ViewMode::VerticalStrip => {
            let w = vp_w.min(VERTICAL_STRIP_MAX_WIDTH_PX);
            (w, w * aspect)
        }
    };

    let raw_phys_w = (logical_w * dpi).max(1.0);
    let raw_phys_h = (logical_h * dpi).max(1.0);
    let max_edge = READER_MAX_RENDER_EDGE as f32;
    let clamp_scale = if raw_phys_w > max_edge || raw_phys_h > max_edge {
        (max_edge / raw_phys_w).min(max_edge / raw_phys_h)
    } else {
        1.0
    };
    let target_phys_w = ((raw_phys_w * clamp_scale).round() as u32).clamp(1, READER_MAX_RENDER_EDGE);
    let target_phys_h = ((raw_phys_h * clamp_scale).round() as u32).clamp(1, READER_MAX_RENDER_EDGE);

    ReaderPageLayout {
        logical_w,
        logical_h,
        target_phys_w,
        target_phys_h,
    }
}

/// Cap `(target_w, target_h)` uniformly so its RGBA8888 buffer (`w * h * 4`) fits within `max_page_bytes`.
pub fn cap_render_dims_for_budget(
    target_w: u32,
    target_h: u32,
    max_page_bytes: usize,
) -> (u32, u32) {
    let w = target_w.max(1);
    let h = target_h.max(1);
    if max_page_bytes == 0 {
        return (w, h);
    }
    let needed = (w as u64).saturating_mul(h as u64).saturating_mul(4);
    let budget = max_page_bytes as u64;
    if needed <= budget {
        return (w, h);
    }
    let scale = ((budget as f64) / (needed as f64)).sqrt();
    let mut cw = ((w as f64) * scale).floor().max(1.0) as u32;
    let mut ch = ((h as f64) * scale).floor().max(1.0) as u32;
    while (cw as u64).saturating_mul(ch as u64).saturating_mul(4) > budget && (cw > 1 || ch > 1) {
        if cw >= ch && cw > 1 {
            cw -= 1;
        } else if ch > 1 {
            ch -= 1;
        } else {
            break;
        }
    }
    (cw, ch)
}

/// Compute the SIMD prescale target width: `viewport_logical_width * dpi * zoom * 1.25`.
pub fn compute_prescale_width(viewport_logical_width: u32, dpi_scale: f32, zoom: f32) -> u32 {
    let raw = (viewport_logical_width.max(320) as f32) * dpi_scale.clamp(0.5, 4.0) * zoom.clamp(0.25, 4.0) * 1.25;
    (raw.round() as u32).clamp(320, 6000)
}

/// Compute HiDPI-aware target decode width for library grid cover cards.
/// Clamped to `[220, 720]` to keep covers sharp on 125%–200% DPI displays without VRAM bloat.
pub fn compute_grid_thumb_decode_width(card_logical_width: u32, dpi_scale: f32) -> u32 {
    let logical = card_logical_width.clamp(140, 420) as f32;
    let scale = dpi_scale.clamp(1.0, 3.0);
    (logical * scale).round().clamp(GRID_THUMB_MIN_WIDTH as f32, GRID_THUMB_MAX_WIDTH as f32) as u32
}

/// Compute HiDPI-aware target decode width for View B page preview thumbnails.
pub fn compute_detail_page_thumb_width(cell_logical_width: u32, dpi_scale: f32) -> u32 {
    let logical = cell_logical_width.clamp(120, 320) as f32;
    let scale = dpi_scale.clamp(1.0, 3.0);
    (logical * scale)
        .round()
        .clamp(DETAIL_PAGE_THUMB_MIN_WIDTH as f32, DETAIL_PAGE_THUMB_MAX_WIDTH as f32) as u32
}

/// Compute HiDPI-aware target width for the View B large cover (248x330 logical px).
/// Adds slight oversampling (1.15x) so fine manga line art remains crisp at 125%–200% DPI.
pub fn compute_detail_cover_width(cover_logical_width: u32, dpi_scale: f32) -> u32 {
    let logical = cover_logical_width.clamp(180, 480) as f32;
    let scale = dpi_scale.clamp(1.0, 3.0);
    (logical * scale * 1.15)
        .round()
        .clamp(DETAIL_COVER_MIN_WIDTH as f32, DETAIL_COVER_MAX_WIDTH as f32) as u32
}

/// Decode a `PagePayload` (jpeg/png/webp/gif/bmp/tiff or PDFium RGBA) into raw uncompressed RGBA8888
/// without scaling so the reader worker can re-render at exact 1:1 physical dimensions without re-decoding.
pub fn decode_raw_rgba(payload: PagePayload) -> Result<DecodedImage, CacheError> {
    let (src_w, src_h, rgba) = match payload {
        PagePayload::Encoded(bytes) => {
            let dyn_img = image::load_from_memory(&bytes)
                .map_err(|e| CacheError::ImageDecode(e.to_string()))?;
            let rgba_img = dyn_img.to_rgba8();
            let (w, h) = rgba_img.dimensions();
            (w, h, rgba_img.into_raw())
        }
        PagePayload::Rgba {
            width,
            height,
            pixels,
        } => (width, height, pixels),
    };

    if src_w == 0 || src_h == 0 {
        return Err(CacheError::ImageDecode("圖片尺寸為 0".to_string()));
    }
    let expected = (src_w as usize)
        .saturating_mul(src_h as usize)
        .saturating_mul(4);
    if rgba.len() != expected {
        return Err(CacheError::ImageDecode(format!(
            "RGBA 像素緩衝長度不符: 實際 {}, 預期 {}",
            rgba.len(),
            expected
        )));
    }

    Ok(DecodedImage::from_rgba(src_w, src_h, rgba))
}

/// Render an already-decoded raw RGBA page into an exact 1:1 physical-pixel bitmap using
/// the requested SIMD filter (downscale and optional upscale) and optional manga line sharpening.
#[allow(clippy::too_many_arguments)]
pub fn render_page_from_raw(
    raw: &DecodedImage,
    target_phys_w: u32,
    target_phys_h: u32,
    filter: ReaderResizeFilter,
    upscale_small_pages: bool,
    sharpen: ReaderSharpenLevel,
    max_page_bytes: usize,
) -> Result<DecodedImage, CacheError> {
    if raw.width == 0 || raw.height == 0 {
        return Err(CacheError::ImageDecode("圖片尺寸為 0".to_string()));
    }

    let (capped_w, capped_h) = cap_render_dims_for_budget(
        target_phys_w.clamp(1, READER_MAX_RENDER_EDGE),
        target_phys_h.clamp(1, READER_MAX_RENDER_EDGE),
        max_page_bytes,
    );

    let needs_downscale = raw.width > capped_w || raw.height > capped_h;
    let needs_upscale = !needs_downscale && (raw.width < capped_w || raw.height < capped_h);

    let (out_w, out_h, mut rgba) = if needs_downscale || (needs_upscale && upscale_small_pages) {
        let resized = simd_resize_rgba_slice_with_filter(
            raw.width,
            raw.height,
            &raw.rgba,
            capped_w,
            capped_h,
            filter,
        )?;
        (capped_w, capped_h, resized)
    } else {
        (raw.width, raw.height, raw.rgba.to_vec())
    };

    if sharpen != ReaderSharpenLevel::Off {
        apply_manga_sharpen_rgba(out_w, out_h, &mut rgba, sharpen);
    }

    Ok(DecodedImage::from_rgba(out_w, out_h, rgba))
}

/// Decode a `PagePayload` and render directly to exact 1:1 physical pixels according to `config`.
/// Returns `(rendered_image, render_key)` ready for `PageCache::insert_with_key`.
pub fn decode_and_render_page(
    payload: PagePayload,
    config: ReaderRenderConfig,
    is_double_spread: bool,
    max_page_bytes: usize,
) -> Result<(DecodedImage, PageRenderKey), CacheError> {
    let raw = decode_raw_rgba(payload)?;
    let layout = compute_reader_page_layout(
        raw.width,
        raw.height,
        config.viewport_w as f32,
        config.viewport_h as f32,
        config.dpi_scale(),
        config.view_mode,
        config.zoom(),
        is_double_spread,
    );
    let rendered = render_page_from_raw(
        &raw,
        layout.target_phys_w,
        layout.target_phys_h,
        config.filter,
        config.upscale_small_pages,
        config.sharpen,
        max_page_bytes,
    )?;
    let key = PageRenderKey {
        target_width: rendered.width,
        target_height: rendered.height,
        source_width: raw.width,
        source_height: raw.height,
        filter: config.filter,
        upscale_small_pages: config.upscale_small_pages,
        sharpen: config.sharpen,
        is_double_spread,
        config_hash: config.signature_hash(),
    };
    Ok((rendered, key))
}

/// Decode a `PagePayload` (jpeg/png/webp/gif/bmp/tiff or PDFium RGBA) and SIMD-downscale to
/// `max_target_width` when the decoded image exceeds it.
pub fn decode_and_prescale(
    payload: PagePayload,
    max_target_width: u32,
) -> Result<DecodedImage, CacheError> {
    let raw = decode_raw_rgba(payload)?;
    if max_target_width > 0 && raw.width > max_target_width {
        let dst_w = max_target_width;
        let dst_h = (((raw.height as f64) * (dst_w as f64) / (raw.width as f64)).round() as u32).max(1);
        let resized = simd_resize_rgba_slice_with_filter(
            raw.width,
            raw.height,
            &raw.rgba,
            dst_w,
            dst_h,
            ReaderResizeFilter::Lanczos3,
        )?;
        Ok(DecodedImage::from_rgba(dst_w, dst_h, resized))
    } else {
        Ok(raw)
    }
}

fn to_fir_filter(filter: ReaderResizeFilter) -> FilterType {
    match filter {
        ReaderResizeFilter::Lanczos3 => FilterType::Lanczos3,
        ReaderResizeFilter::Mitchell => FilterType::Mitchell,
        ReaderResizeFilter::CatmullRom => FilterType::CatmullRom,
    }
}

/// Resize an owned RGBA8888 pixel buffer with SIMD (`fast_image_resize`, Lanczos3 filter).
pub fn simd_resize_rgba(
    src_w: u32,
    src_h: u32,
    src_rgba: Vec<u8>,
    dst_w: u32,
    dst_h: u32,
) -> Result<Vec<u8>, CacheError> {
    simd_resize_rgba_with_filter(
        src_w,
        src_h,
        src_rgba,
        dst_w,
        dst_h,
        ReaderResizeFilter::Lanczos3,
    )
}

/// Resize an owned RGBA8888 pixel buffer with SIMD using the specified `ReaderResizeFilter`.
pub fn simd_resize_rgba_with_filter(
    src_w: u32,
    src_h: u32,
    src_rgba: Vec<u8>,
    dst_w: u32,
    dst_h: u32,
    filter: ReaderResizeFilter,
) -> Result<Vec<u8>, CacheError> {
    let src_image = FirImage::from_vec_u8(src_w, src_h, src_rgba, PixelType::U8x4)
        .map_err(|e| CacheError::Resize(e.to_string()))?;
    let mut dst_image = FirImage::new(dst_w, dst_h, PixelType::U8x4);

    let mut resizer = Resizer::new();
    let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(to_fir_filter(filter)));
    resizer
        .resize(&src_image, &mut dst_image, Some(&options))
        .map_err(|e| CacheError::Resize(e.to_string()))?;

    Ok(dst_image.into_vec())
}

/// Zero-copy-input SIMD resize from a borrowed RGBA8888 slice using `ReaderResizeFilter`.
pub fn simd_resize_rgba_slice_with_filter(
    src_w: u32,
    src_h: u32,
    src_rgba: &[u8],
    dst_w: u32,
    dst_h: u32,
    filter: ReaderResizeFilter,
) -> Result<Vec<u8>, CacheError> {
    let src_image = FirImageRef::new(src_w, src_h, src_rgba, PixelType::U8x4)
        .map_err(|e| CacheError::Resize(e.to_string()))?;
    let mut dst_image = FirImage::new(dst_w, dst_h, PixelType::U8x4);

    let mut resizer = Resizer::new();
    let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(to_fir_filter(filter)));
    resizer
        .resize(&src_image, &mut dst_image, Some(&options))
        .map_err(|e| CacheError::Resize(e.to_string()))?;

    Ok(dst_image.into_vec())
}

/// Lightweight, overshoot-clamped luminance unsharp mask tailored for manga linework & text.
///
/// Uses a 3x3 integer Gaussian blur `[1,2,1; 2,4,2; 1,2,1]/16` on BT.601 luminance with a
/// small deadzone (`|diff| <= 3`) to avoid amplifying halftone/screentone noise, then adds
/// the clamped luminance delta equally across RGB channels (preserving color balance & alpha).
pub fn apply_manga_sharpen_rgba(
    width: u32,
    height: u32,
    rgba: &mut [u8],
    level: ReaderSharpenLevel,
) {
    let (gain_q8, max_delta, deadzone): (i32, i32, i32) = match level {
        ReaderSharpenLevel::Off => return,
        ReaderSharpenLevel::Light => (92, 28, 3),
        ReaderSharpenLevel::Medium => (168, 48, 3),
    };

    let w = width as usize;
    let h = height as usize;
    if w < 3 || h < 3 {
        return;
    }
    let expected = match w.checked_mul(h).and_then(|px| px.checked_mul(4)) {
        Some(n) if rgba.len() >= n => n,
        _ => return,
    };

    let mut luma = vec![0u8; w * h];
    for (dst, px) in luma.iter_mut().zip(rgba[..expected].as_chunks::<4>().0) {
        let y = (77 * i32::from(px[0]) + 150 * i32::from(px[1]) + 29 * i32::from(px[2])) >> 8;
        *dst = y as u8;
    }

    for y in 1..(h - 1) {
        let prev_row = &luma[(y - 1) * w..y * w];
        let curr_row = &luma[y * w..(y + 1) * w];
        let next_row = &luma[(y + 1) * w..(y + 2) * w];
        let rgba_row = &mut rgba[(y * w * 4)..((y + 1) * w * 4)];

        for x in 1..(w - 1) {
            let center = i32::from(curr_row[x]);
            let blur = (i32::from(prev_row[x - 1])
                + 2 * i32::from(prev_row[x])
                + i32::from(prev_row[x + 1])
                + 2 * i32::from(curr_row[x - 1])
                + 4 * center
                + 2 * i32::from(curr_row[x + 1])
                + i32::from(next_row[x - 1])
                + 2 * i32::from(next_row[x])
                + i32::from(next_row[x + 1])
                + 8)
                >> 4;

            let diff = center - blur;
            if diff.abs() <= deadzone {
                continue;
            }
            let delta = ((diff * gain_q8) >> 8).clamp(-max_delta, max_delta);
            if delta == 0 {
                continue;
            }
            let base = x * 4;
            rgba_row[base] = (i32::from(rgba_row[base]) + delta).clamp(0, 255) as u8;
            rgba_row[base + 1] = (i32::from(rgba_row[base + 1]) + delta).clamp(0, 255) as u8;
            rgba_row[base + 2] = (i32::from(rgba_row[base + 2]) + delta).clamp(0, 255) as u8;
        }
    }
}

/// Decode a cover payload, SIMD-downscale with Lanczos3 to `thumb_width` (default 520px),
/// and encode to lossy WebP (`webp` crate, default Q88).
pub fn encode_cover_webp(
    payload: PagePayload,
    thumb_width: u32,
    quality: f32,
) -> Result<Vec<u8>, CacheError> {
    let w = if thumb_width == 0 {
        DEFAULT_THUMB_WIDTH
    } else {
        thumb_width
    };
    let decoded = decode_and_prescale(payload, w)?;
    let encoder = webp::Encoder::from_rgba(&decoded.rgba, decoded.width, decoded.height);
    let webp_mem = encoder.encode(quality.clamp(10.0, 100.0));
    if webp_mem.is_empty() {
        return Err(CacheError::WebpEncode("WebP 編碼結果為空".to_string()));
    }
    Ok(webp_mem.to_vec())
}

/// Convenience helper encoding a cover payload using a `ThumbQualityPreset`.
pub fn encode_cover_webp_with_preset(
    payload: PagePayload,
    preset: ThumbQualityPreset,
) -> Result<Vec<u8>, CacheError> {
    encode_cover_webp(payload, preset.width(), preset.webp_quality())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn simd_prescale_downscales_high_res_image_and_preserves_aspect() {
        // Simulated 3000x4200 high-res manga page (~50 MB RGBA)
        let src_w = 3000;
        let src_h = 4200;
        let pixels = vec![128u8; (src_w * src_h * 4) as usize];

        let target_w = compute_prescale_width(1280, 1.0, 1.0); // 1600px
        assert_eq!(target_w, 1600);

        let decoded = decode_and_prescale(
            PagePayload::Rgba {
                width: src_w,
                height: src_h,
                pixels,
            },
            target_w,
        )
        .expect("SIMD prescale should succeed");

        assert_eq!(decoded.width, 1600);
        assert_eq!(decoded.height, 2240);
        assert_eq!(decoded.byte_size(), 1600 * 2240 * 4);
    }

    #[test]
    fn encodes_cover_to_lossy_webp_and_decodes_back() {
        let pixels = vec![200u8; 600 * 800 * 4];
        let webp_bytes = encode_cover_webp(
            PagePayload::Rgba {
                width: 600,
                height: 800,
                pixels,
            },
            360,
            DEFAULT_THUMB_WEBP_QUALITY,
        )
        .expect("WebP encode should succeed");

        // RIFF....WEBP header
        assert!(webp_bytes.len() > 12);
        assert_eq!(&webp_bytes[0..4], b"RIFF");
        assert_eq!(&webp_bytes[8..12], b"WEBP");

        // Round-trip decode with image crate's webp feature
        let decoded = decode_and_prescale(PagePayload::Encoded(webp_bytes), 0)
            .expect("WebP decode should succeed");
        assert_eq!(decoded.width, 360);
        assert_eq!(decoded.height, 480);
    }

    #[test]
    fn hidpi_target_width_helpers_scale_and_clamp_properly() {
        // Grid cover thumbs: 220px logical card across 100%/125%/150%/200%/300% DPI
        assert_eq!(compute_grid_thumb_decode_width(220, 1.0), 220);
        assert_eq!(compute_grid_thumb_decode_width(220, 1.25), 275);
        assert_eq!(compute_grid_thumb_decode_width(220, 1.5), 330);
        assert_eq!(compute_grid_thumb_decode_width(220, 2.0), 440);
        // Large card + 3x DPI must stay capped at GRID_THUMB_MAX_WIDTH (720)
        assert_eq!(compute_grid_thumb_decode_width(320, 3.0), GRID_THUMB_MAX_WIDTH);
        assert_eq!(compute_grid_thumb_decode_width(140, 1.0), GRID_THUMB_MIN_WIDTH);

        // Detail page thumbnails
        assert_eq!(compute_detail_page_thumb_width(190, 1.0), 220);
        assert_eq!(compute_detail_page_thumb_width(190, 1.5), 285);
        assert_eq!(compute_detail_page_thumb_width(190, 2.0), 380);
        assert_eq!(compute_detail_page_thumb_width(300, 3.0), DETAIL_PAGE_THUMB_MAX_WIDTH);

        // Detail large cover (248px logical)
        assert_eq!(compute_detail_cover_width(248, 1.0), DETAIL_COVER_MIN_WIDTH);
        assert!(compute_detail_cover_width(248, 1.5) > 360);
        assert!(compute_detail_cover_width(248, 2.0) > 520);
        assert_eq!(compute_detail_cover_width(480, 3.0), DETAIL_COVER_MAX_WIDTH);
    }

    #[test]
    fn encodes_all_three_thumbnail_presets_with_lanczos3_webp() {
        let pixels = vec![160u8; 1000 * 1400 * 4];
        for (preset, expected_w, expected_h) in [
            (ThumbQualityPreset::Compact, 360, 504),
            (ThumbQualityPreset::StandardHd, 520, 728),
            (ThumbQualityPreset::UltraHd, 720, 1008),
        ] {
            let webp_bytes = encode_cover_webp_with_preset(
                PagePayload::Rgba {
                    width: 1000,
                    height: 1400,
                    pixels: pixels.clone(),
                },
                preset,
            )
            .expect("WebP preset encode should succeed");
            assert_eq!(&webp_bytes[0..4], b"RIFF");
            assert_eq!(&webp_bytes[8..12], b"WEBP");

            let decoded = decode_and_prescale(PagePayload::Encoded(webp_bytes), 0)
                .expect("WebP preset decode should succeed");
            assert_eq!(decoded.width, expected_w);
            assert_eq!(decoded.height, expected_h);
        }
    }

    #[test]
    fn decodes_gif_bmp_tiff_and_degrades_gracefully_on_corrupt_bytes() {
        use image::{ImageBuffer, ImageFormat, Rgba};
        use std::io::Cursor;

        let src = ImageBuffer::from_pixel(32, 48, Rgba([40u8, 180, 220, 255]));
        for fmt in [ImageFormat::Gif, ImageFormat::Bmp, ImageFormat::Tiff] {
            let mut cursor = Cursor::new(Vec::new());
            src.write_to(&mut cursor, fmt)
                .expect("encoding test fixture should succeed");
            let decoded = decode_and_prescale(PagePayload::Encoded(cursor.into_inner()), 0)
                .unwrap_or_else(|e| panic!("decoding {fmt:?} failed: {e}"));
            assert_eq!(decoded.width, 32);
            assert_eq!(decoded.height, 48);
            assert_eq!(decoded.rgba[3], 255);
        }

        // Corrupted / truncated payloads must return Err, never panic
        for garbage in [
            b"".as_slice(),
            b"GIF89a\x01\x00".as_slice(),
            b"BM\x00\x00\x00\x00".as_slice(),
            b"II*\x00\xFF\xFF".as_slice(),
            b"not an image at all".as_slice(),
        ] {
            assert!(decode_and_prescale(PagePayload::Encoded(garbage.to_vec()), 360).is_err());
        }
    }

    #[test]
    fn compute_reader_page_layout_exact_1to1_across_all_modes_and_dpis() {
        // Portrait manga page 1200x1680 (aspect = 1.4), viewport 1360x860
        let (src_w, src_h) = (1200, 1680);
        let (vp_w, vp_h) = (1360.0, 860.0);

        for dpi in [1.0_f32, 1.25, 1.5, 2.0] {
            // 1. FitWidth @ zoom 1.0
            let fw = compute_reader_page_layout(
                src_w,
                src_h,
                vp_w,
                vp_h,
                dpi,
                ViewMode::FitWidth,
                1.0,
                false,
            );
            assert_eq!(fw.target_phys_w, (vp_w * dpi).round() as u32);
            assert_eq!(fw.target_phys_h, (vp_w * 1.4 * dpi).round() as u32);
            let (sw, sh) = fw.snapped_logical_size(dpi);
            assert!((sw * dpi - fw.target_phys_w as f32).abs() < 1e-3);
            assert!((sh * dpi - fw.target_phys_h as f32).abs() < 1e-3);

            // 2. FitHeight @ zoom 1.0 (height-constrained: logical 614.2857 x 860)
            let fh = compute_reader_page_layout(
                src_w,
                src_h,
                vp_w,
                vp_h,
                dpi,
                ViewMode::FitHeight,
                1.0,
                false,
            );
            assert_eq!(fh.target_phys_h, (vp_h * dpi).round() as u32);
            assert_eq!(fh.target_phys_w, ((vp_h / 1.4) * dpi).round() as u32);

            // 3. DoublePageRtl side-by-side (each slot = (1360 - 4)/2 = 678 x 860)
            let dp = compute_reader_page_layout(
                src_w,
                src_h,
                vp_w,
                vp_h,
                dpi,
                ViewMode::DoublePageRtl,
                1.0,
                true,
            );
            // 860 / 1.4 = 614.29 <= 678 -> height constrained
            assert_eq!(dp.target_phys_h, (vp_h * dpi).round() as u32);
            assert_eq!(dp.target_phys_w, ((vp_h / 1.4) * dpi).round() as u32);

            // DoublePageRtl width-constrained (wider single page 1200x1200 in narrow viewport 1000x900 -> slot 498)
            let dp_wide = compute_reader_page_layout(
                1200,
                1200,
                1000.0,
                900.0,
                dpi,
                ViewMode::DoublePageRtl,
                1.0,
                true,
            );
            assert_eq!(dp_wide.target_phys_w, (498.0 * dpi).round() as u32);
            assert_eq!(dp_wide.target_phys_h, (498.0 * dpi).round() as u32);

            // 4. VerticalStrip (capped at 1100 logical px)
            let vs = compute_reader_page_layout(
                src_w,
                src_h,
                vp_w,
                vp_h,
                dpi,
                ViewMode::VerticalStrip,
                1.0,
                false,
            );
            assert_eq!(vs.target_phys_w, (1100.0 * dpi).round() as u32);
            assert_eq!(vs.target_phys_h, (1100.0 * 1.4 * dpi).round() as u32);
        }

        // Narrow viewport in VerticalStrip uses viewport width (< 1100)
        let vs_narrow = compute_reader_page_layout(
            1200,
            1680,
            960.0,
            720.0,
            1.5,
            ViewMode::VerticalStrip,
            1.0,
            false,
        );
        assert_eq!(vs_narrow.target_phys_w, 1440);
        assert_eq!(vs_narrow.target_phys_h, 2016);

        // Extreme zoom clamps longest edge to READER_MAX_RENDER_EDGE (6000px) preserving aspect
        let extreme = compute_reader_page_layout(
            1200,
            1680,
            1920.0,
            1080.0,
            2.0,
            ViewMode::FitWidth,
            4.0,
            false,
        );
        assert_eq!(extreme.target_phys_h, READER_MAX_RENDER_EDGE);
        assert!(extreme.target_phys_w <= READER_MAX_RENDER_EDGE);
        let ratio = (extreme.target_phys_h as f32) / (extreme.target_phys_w as f32);
        assert!((ratio - 1.4).abs() < 0.01);
    }

    #[test]
    fn simd_downscale_and_upscale_work_across_all_filters_and_respect_budget() {
        // High-res downscale test across all 3 filters
        let hi_raw = DecodedImage::from_rgba(1600, 2240, vec![180u8; 1600 * 2240 * 4]);
        for filter in [
            ReaderResizeFilter::Lanczos3,
            ReaderResizeFilter::Mitchell,
            ReaderResizeFilter::CatmullRom,
        ] {
            let down = render_page_from_raw(
                &hi_raw,
                800,
                1120,
                filter,
                true,
                ReaderSharpenLevel::Off,
                64 * 1024 * 1024,
            )
            .expect("downscale should succeed");
            assert_eq!((down.width, down.height), (800, 1120));
        }

        // Low-res small scan (600x840) upscaled to 1200x1680 when upscale_small_pages = true
        let lo_raw = DecodedImage::from_rgba(600, 840, vec![210u8; 600 * 840 * 4]);
        for filter in [
            ReaderResizeFilter::Lanczos3,
            ReaderResizeFilter::Mitchell,
            ReaderResizeFilter::CatmullRom,
        ] {
            let up = render_page_from_raw(
                &lo_raw,
                1200,
                1680,
                filter,
                true,
                ReaderSharpenLevel::Off,
                64 * 1024 * 1024,
            )
            .expect("upscale should succeed");
            assert_eq!((up.width, up.height), (1200, 1680));
        }

        // When upscale_small_pages = false, keep original dimensions without upscaling
        let no_up = render_page_from_raw(
            &lo_raw,
            1200,
            1680,
            ReaderResizeFilter::Lanczos3,
            false,
            ReaderSharpenLevel::Off,
            64 * 1024 * 1024,
        )
        .expect("no-upscale render should succeed");
        assert_eq!((no_up.width, no_up.height), (600, 840));

        // Memory budget cap: 4000x5600 (~89.6 MB) capped to 16 MB budget stays strictly <= 16 MB
        let budget = 16 * 1024 * 1024;
        let (cw, ch) = cap_render_dims_for_budget(4000, 5600, budget);
        assert!((cw as usize) * (ch as usize) * 4 <= budget);
        assert!(cw < 4000 && ch < 5600);
    }

    #[test]
    fn manga_sharpen_enhances_edges_preserves_alpha_and_never_panics_on_edge_cases() {
        // 1. Degenerate / tiny buffers never panic
        for (w, h, len) in [(0, 0, 0), (1, 1, 4), (2, 2, 16), (10, 10, 8)] {
            let mut buf = vec![128u8; len];
            apply_manga_sharpen_rgba(w, h, &mut buf, ReaderSharpenLevel::Medium);
        }

        // 2. High-contrast vertical black line on white background (simulating manga linework)
        let (w, h) = (16u32, 16u32);
        let mut base = vec![240u8; (w * h * 4) as usize];
        for y in 0..h {
            for x in 0..w {
                let idx = ((y * w + x) * 4) as usize;
                let v = if x == 8 {
                    30u8
                } else if x == 7 || x == 9 {
                    160u8
                } else {
                    240u8
                };
                base[idx] = v;
                base[idx + 1] = v;
                base[idx + 2] = v;
                base[idx + 3] = 200u8; // distinct non-255 alpha to verify preservation
            }
        }

        let mut off_buf = base.clone();
        apply_manga_sharpen_rgba(w, h, &mut off_buf, ReaderSharpenLevel::Off);
        assert_eq!(off_buf, base, "Off sharpen must be an exact no-op");

        let mut light_buf = base.clone();
        apply_manga_sharpen_rgba(w, h, &mut light_buf, ReaderSharpenLevel::Light);

        let mut med_buf = base.clone();
        apply_manga_sharpen_rgba(w, h, &mut med_buf, ReaderSharpenLevel::Medium);

        // Dark center line (x=8, y=8) gets darker/crisper, Medium stronger than Light
        let line_idx = ((8 * w + 8) * 4) as usize;
        assert!(light_buf[line_idx] < base[line_idx]);
        assert!(med_buf[line_idx] <= light_buf[line_idx]);

        // Flat background (x=2, y=8) stays completely untouched
        let flat_idx = ((8 * w + 2) * 4) as usize;
        assert_eq!(light_buf[flat_idx], base[flat_idx]);
        assert_eq!(med_buf[flat_idx], base[flat_idx]);

        // Alpha channel is preserved on every pixel
        for px in med_buf.as_chunks::<4>().0 {
            assert_eq!(px[3], 200u8);
        }
    }
}
