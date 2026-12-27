//! Bounded image decoding, reusable SIMD resampling, and WebP thumbnail encoding.

use super::layout::{
    DEFAULT_THUMB_WIDTH, READER_MAX_RENDER_EDGE, ReaderRenderConfig, cap_render_dims_for_budget,
    compute_reader_page_layout_with_strip_width,
};
use super::lru::{DecodedImage, PageRenderKey};
use super::sharpen::apply_manga_sharpen_rgba;
use crate::archive::PagePayload;
use crate::error::CacheError;
use crate::model::{ReaderResizeFilter, ReaderSharpenLevel, ThumbQualityPreset};
use fast_image_resize::images::{Image as FirImage, ImageRef as FirImageRef};
use fast_image_resize::{FilterType, PixelType, ResizeAlg, ResizeOptions, Resizer};
use image::{ImageReader, Limits};
use std::cell::RefCell;
use std::io::Cursor;

const MAX_DECODE_DIMENSION: u32 = 16_384;
const MAX_DECODE_ALLOC_BYTES: u64 = 256 * 1024 * 1024;
const RESIZER_RESET_THRESHOLD_PIXELS: u64 = 16_000_000;

thread_local! {
    static TL_RESIZER: RefCell<Resizer> = RefCell::new(Resizer::new());
}

/// Decode a `PagePayload` (jpeg/png/webp/gif/bmp/tiff or PDFium RGBA) into raw uncompressed RGBA8888
/// with strict dimension & allocation limits to prevent image decompression bombs.
pub fn decode_raw_rgba(payload: PagePayload) -> Result<DecodedImage, CacheError> {
    let (src_w, src_h, rgba) = match payload {
        PagePayload::Encoded(bytes) => decode_encoded_bytes(&bytes)?,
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

fn decode_encoded_bytes(bytes: &[u8]) -> Result<(u32, u32, Vec<u8>), CacheError> {
    let mut reader = ImageReader::new(Cursor::new(bytes))
        .with_guessed_format()
        .map_err(|e| CacheError::ImageDecode(e.to_string()))?;
    let mut limits = Limits::default();
    limits.max_image_width = Some(MAX_DECODE_DIMENSION);
    limits.max_image_height = Some(MAX_DECODE_DIMENSION);
    limits.max_alloc = Some(MAX_DECODE_ALLOC_BYTES);
    reader.limits(limits);

    let dyn_img = reader
        .decode()
        .map_err(|e| CacheError::ImageDecode(e.to_string()))?;
    let rgba_img = dyn_img.into_rgba8();
    let (w, h) = rgba_img.dimensions();
    Ok((w, h, rgba_img.into_raw()))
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
            raw.width, raw.height, &raw.rgba, capped_w, capped_h, filter,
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
pub fn decode_and_render_page(
    payload: PagePayload,
    config: ReaderRenderConfig,
    is_double_spread: bool,
    max_page_bytes: usize,
) -> Result<(DecodedImage, PageRenderKey), CacheError> {
    let raw = decode_raw_rgba(payload)?;
    let layout = compute_reader_page_layout_with_strip_width(
        raw.width,
        raw.height,
        config.viewport_w as f32,
        config.viewport_h as f32,
        config.dpi_scale(),
        config.view_mode,
        config.zoom(),
        is_double_spread,
        config.strip_width_px,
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

/// Decode a `PagePayload` and SIMD-downscale to `max_target_width` when exceeded.
pub fn decode_and_prescale(
    payload: PagePayload,
    max_target_width: u32,
) -> Result<DecodedImage, CacheError> {
    let raw = decode_raw_rgba(payload)?;
    if max_target_width > 0 && raw.width > max_target_width {
        let dst_w = max_target_width;
        let dst_h =
            (((raw.height as f64) * (dst_w as f64) / (raw.width as f64)).round() as u32).max(1);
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
    simd_resize_rgba_slice_with_filter(
        src_w,
        src_h,
        &src_rgba,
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
    simd_resize_rgba_slice_with_filter(src_w, src_h, &src_rgba, dst_w, dst_h, filter)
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
    let options = ResizeOptions::new().resize_alg(ResizeAlg::Convolution(to_fir_filter(filter)));

    TL_RESIZER.with(|cell| {
        let mut resizer = cell.borrow_mut();
        let res = resizer
            .resize(&src_image, &mut dst_image, Some(&options))
            .map_err(|e| CacheError::Resize(e.to_string()));
        let pixels = u64::from(src_w)
            .saturating_mul(u64::from(src_h))
            .max(u64::from(dst_w).saturating_mul(u64::from(dst_h)));
        if pixels >= RESIZER_RESET_THRESHOLD_PIXELS {
            resizer.reset_internal_buffers();
        }
        res
    })?;

    Ok(dst_image.into_vec())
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
