//! Reader navigation state machine, double-page helpers, and VerticalStrip / DetailView layout math.

mod strip;
mod wheel;

#[cfg(test)]
mod tests;

pub use strip::{
    DEFAULT_STRIP_ASPECT_RATIO, DETAIL_THUMB_GRID_TOP_PAD_PX, DETAIL_THUMB_ROW_HEIGHT_PX,
    STRIP_MIN_ROW_HEIGHT_PX, compute_detail_thumb_visible_rows, compute_strip_page_at_scroll_y,
    compute_strip_page_offset_y, compute_strip_row_height, compute_strip_row_height_with_max_width,
    compute_strip_total_height, map_listview_scroll_y_to_cumulative,
};
pub use wheel::{
    EdgeFeedback, EdgeLatchState, NavAction, ReaderNavigator, ScrollAnchor, ViewportMetrics,
};

/// Whether double-page mode should pair `current_page` with `current_page + 1`.
pub fn should_show_double_spread(
    current_page: usize,
    page_count: usize,
    current_is_wide: bool,
    single_cover: bool,
) -> bool {
    should_show_double_spread_with_offset(
        current_page,
        page_count,
        current_is_wide,
        single_cover,
        0,
    )
}

/// Variant supporting `double_page_offset` (`0` or `1`) to fix misaligned spreads caused by extra cover/ad pages (`#7`).
pub fn should_show_double_spread_with_offset(
    current_page: usize,
    page_count: usize,
    current_is_wide: bool,
    single_cover: bool,
    double_page_offset: u8,
) -> bool {
    if current_is_wide || (current_page + 1) >= page_count {
        return false;
    }
    let solo_prefix = usize::from(single_cover) + usize::from(double_page_offset != 0);
    current_page >= solo_prefix
}

/// Compute target page when flipping forward/backward in double-page mode,
/// properly keeping page 0 solo when `single_cover` is enabled.
pub fn compute_double_page_target(
    current_page: usize,
    page_count: usize,
    current_is_wide: bool,
    single_cover: bool,
    going_next: bool,
) -> usize {
    compute_double_page_target_with_offset(
        current_page,
        page_count,
        current_is_wide,
        single_cover,
        0,
        going_next,
    )
}

/// Variant supporting `double_page_offset` (`0` or `1`) for misaligned spread correction (`#7`).
pub fn compute_double_page_target_with_offset(
    current_page: usize,
    page_count: usize,
    current_is_wide: bool,
    single_cover: bool,
    double_page_offset: u8,
    going_next: bool,
) -> usize {
    let last_idx = page_count.saturating_sub(1);
    let solo_prefix = usize::from(single_cover) + usize::from(double_page_offset != 0);
    if going_next {
        let step = if current_is_wide || current_page < solo_prefix {
            1
        } else {
            2
        };
        (current_page + step).min(last_idx)
    } else if current_page <= solo_prefix {
        current_page.saturating_sub(1)
    } else if current_page == solo_prefix + 1 {
        solo_prefix
    } else {
        let step = if current_is_wide { 1 } else { 2 };
        current_page.saturating_sub(step)
    }
}
