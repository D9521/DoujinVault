//! Image decoding, SIMD prescaling (`fast_image_resize`), and lossy WebP thumbnail generation.

mod decode;
mod layout;
pub mod lru;
mod sharpen;

#[cfg(test)]
mod tests;

pub use decode::{
    decode_and_prescale, decode_and_render_page, decode_raw_rgba, encode_cover_webp,
    encode_cover_webp_with_preset, render_page_from_raw, simd_resize_rgba,
    simd_resize_rgba_slice_with_filter, simd_resize_rgba_with_filter,
};
pub use layout::{
    DEFAULT_THUMB_WEBP_QUALITY, DEFAULT_THUMB_WIDTH, DETAIL_COVER_MAX_WIDTH,
    DETAIL_COVER_MIN_WIDTH, DETAIL_PAGE_THUMB_MAX_WIDTH, DETAIL_PAGE_THUMB_MIN_WIDTH,
    DOUBLE_PAGE_GUTTER_PX, GRID_THUMB_MAX_WIDTH, GRID_THUMB_MIN_WIDTH, READER_MAX_RENDER_EDGE,
    ReaderPageLayout, ReaderRenderConfig, VERTICAL_STRIP_MAX_WIDTH_PX, cap_render_dims_for_budget,
    compute_detail_cover_width, compute_detail_page_thumb_width, compute_grid_thumb_decode_width,
    compute_prescale_width, compute_reader_page_layout,
    compute_reader_page_layout_with_strip_width,
};
pub use lru::{
    DecodedImage, GenerationCounter, PageCache, PageRenderKey, ThumbCache, plan_preload_indices,
    plan_preload_indices_with_ahead,
};
pub use sharpen::apply_manga_sharpen_rgba;
