//! VerticalStrip row geometry and DetailView lazy thumbnail viewport calculations.

use crate::cache::VERTICAL_STRIP_MAX_WIDTH_PX;

/// Fallback height/width aspect ratio for undecoded pages in `ViewMode::VerticalStrip`.
pub const DEFAULT_STRIP_ASPECT_RATIO: f32 = 1.42;
/// Minimum logical row height in `ViewMode::VerticalStrip` (must match `reader.slint`).
pub const STRIP_MIN_ROW_HEIGHT_PX: f32 = 400.0;
/// Maximum probe offset from top of viewport when mapping scroll Y to active page.
const STRIP_PAGE_PROBE_MAX_PX: f32 = 300.0;

/// Logical row height of each 6-column thumbnail row in `DetailView` (must match `detail.slint`).
pub const DETAIL_THUMB_ROW_HEIGHT_PX: f32 = 218.0;
/// Top padding before the first thumbnail row in `DetailView` (must match `detail.slint`).
pub const DETAIL_THUMB_GRID_TOP_PAD_PX: f32 = 8.0;
const DETAIL_THUMB_PRELOAD_ABOVE: usize = 2;
const DETAIL_THUMB_PRELOAD_BELOW: usize = 3;

fn sanitize_non_negative(v: f32) -> f32 {
    if v.is_finite() { v.max(0.0) } else { 0.0 }
}

/// Compute the exact logical row height (in logical px) of a single page in `ViewMode::VerticalStrip`.
pub fn compute_strip_row_height(viewport_w: f32, dpi_scale: f32, aspect_ratio: f32) -> f32 {
    compute_strip_row_height_with_max_width(
        viewport_w,
        dpi_scale,
        aspect_ratio,
        VERTICAL_STRIP_MAX_WIDTH_PX,
    )
}

/// Variant supporting custom max strip width / zoomed width (`#7`).
pub fn compute_strip_row_height_with_max_width(
    viewport_w: f32,
    dpi_scale: f32,
    aspect_ratio: f32,
    max_width_px: f32,
) -> f32 {
    let vp_w = sanitize_non_negative(viewport_w);
    let dpi = if dpi_scale.is_finite() {
        dpi_scale.max(0.5)
    } else {
        1.0
    };
    let ar = if aspect_ratio.is_finite() && aspect_ratio > 0.0 {
        aspect_ratio
    } else {
        DEFAULT_STRIP_ASPECT_RATIO
    };
    let max_w = if max_width_px.is_finite() && max_width_px > 0.0 {
        max_width_px
    } else {
        VERTICAL_STRIP_MAX_WIDTH_PX
    };
    let content_w = vp_w.min(max_w);
    let snapped_h = (content_w * ar * dpi).round() / dpi;
    snapped_h.max(STRIP_MIN_ROW_HEIGHT_PX)
}

/// Compute the cumulative logical Y offset (in logical px) of the top of `page_index`
/// in `ViewMode::VerticalStrip`.
pub fn compute_strip_page_offset_y(
    page_index: usize,
    aspect_ratios: &[f32],
    viewport_w: f32,
    dpi_scale: f32,
) -> f32 {
    let mut offset = 0.0_f32;
    for i in 0..page_index {
        let ar = aspect_ratios
            .get(i)
            .copied()
            .unwrap_or(DEFAULT_STRIP_ASPECT_RATIO);
        offset += compute_strip_row_height(viewport_w, dpi_scale, ar);
    }
    offset
}

/// Compute the total logical height of all rows in `ViewMode::VerticalStrip`.
pub fn compute_strip_total_height(aspect_ratios: &[f32], viewport_w: f32, dpi_scale: f32) -> f32 {
    compute_strip_page_offset_y(aspect_ratios.len(), aspect_ratios, viewport_w, dpi_scale)
}

/// Normalize a virtualized Slint `ListView` scroll offset (`-content_y`) into cumulative
/// logical-pixel coordinates suitable for [`compute_strip_page_at_scroll_y`].
pub fn map_listview_scroll_y_to_cumulative(
    scroll_y: f32,
    list_content_height: f32,
    aspect_ratios: &[f32],
    viewport_w: f32,
    dpi_scale: f32,
) -> f32 {
    let clamped_y = sanitize_non_negative(scroll_y);
    if aspect_ratios.is_empty() || !list_content_height.is_finite() || list_content_height <= 0.0 {
        return clamped_y;
    }
    let avg_h = list_content_height / (aspect_ratios.len() as f32);
    if !avg_h.is_finite() || avg_h <= 1.0 {
        return clamped_y;
    }
    let max_idx = aspect_ratios.len() - 1;
    let idx = ((clamped_y / avg_h).floor() as usize).min(max_idx);
    let rem = (clamped_y - (idx as f32) * avg_h).max(0.0);
    compute_strip_page_offset_y(idx, aspect_ratios, viewport_w, dpi_scale) + rem
}

/// Compute the inclusive row range `[start_row, end_row]` of `DetailView` page thumbnails
/// that should be decoded/kept warm for the current unified `ScrollView` position.
pub fn compute_detail_thumb_visible_rows(
    scroll_y: f32,
    visible_height: f32,
    grid_top_y: f32,
    total_rows: usize,
) -> Option<(usize, usize)> {
    if total_rows == 0 {
        return None;
    }
    let last_row = total_rows - 1;
    let clamped_scroll = sanitize_non_negative(scroll_y);
    let clamped_vh = sanitize_non_negative(visible_height);
    let clamped_grid_top = sanitize_non_negative(grid_top_y);

    let rows_origin_y = clamped_grid_top + DETAIL_THUMB_GRID_TOP_PAD_PX;
    let viewport_bottom = clamped_scroll + clamped_vh;
    if viewport_bottom <= rows_origin_y {
        return Some((0, DETAIL_THUMB_PRELOAD_BELOW.min(last_row)));
    }

    let rel_top = (clamped_scroll - rows_origin_y).max(0.0);
    let rel_bottom = (viewport_bottom - rows_origin_y).max(0.0);
    let first_visible = (rel_top / DETAIL_THUMB_ROW_HEIGHT_PX).floor() as usize;
    let last_visible = (rel_bottom / DETAIL_THUMB_ROW_HEIGHT_PX).floor() as usize;

    let start = first_visible
        .saturating_sub(DETAIL_THUMB_PRELOAD_ABOVE)
        .min(last_row);
    let end = (last_visible + DETAIL_THUMB_PRELOAD_BELOW).min(last_row);
    Some((start, end))
}

/// Map a positive `ListView` scroll offset (`-viewport_y / 1px`) back to the primary
/// visible page index in `ViewMode::VerticalStrip`.
pub fn compute_strip_page_at_scroll_y(
    scroll_y: f32,
    viewport_h: f32,
    aspect_ratios: &[f32],
    viewport_w: f32,
    dpi_scale: f32,
) -> usize {
    if aspect_ratios.is_empty() {
        return 0;
    }
    let clamped_scroll_y = sanitize_non_negative(scroll_y);
    let clamped_vp_h = sanitize_non_negative(viewport_h);
    let probe_offset = (clamped_vp_h / 3.0).min(STRIP_PAGE_PROBE_MAX_PX);
    let probe_y = clamped_scroll_y + probe_offset;

    let mut acc = 0.0_f32;
    for (idx, &ar) in aspect_ratios.iter().enumerate() {
        acc += compute_strip_row_height(viewport_w, dpi_scale, ar);
        if probe_y < acc {
            return idx;
        }
    }
    aspect_ratios.len() - 1
}
