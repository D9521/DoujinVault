//! Reader navigation state machine, double-page helpers, and VerticalStrip / DetailView layout math.

mod strip;
mod wheel;

#[cfg(test)]
mod tests;

pub use strip::{
    DEFAULT_STRIP_ASPECT_RATIO, DETAIL_THUMB_GRID_TOP_PAD_PX, DETAIL_THUMB_ROW_HEIGHT_PX,
    STRIP_MIN_ROW_HEIGHT_PX, compute_detail_thumb_visible_rows, compute_strip_page_at_scroll_y,
    compute_strip_page_offset_y, compute_strip_row_height, compute_strip_total_height,
    map_listview_scroll_y_to_cumulative,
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
    if current_is_wide || (current_page + 1) >= page_count {
        return false;
    }
    !(single_cover && current_page == 0)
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
    let last_idx = page_count.saturating_sub(1);
    if going_next {
        let step = if current_is_wide || (single_cover && current_page == 0) {
            1
        } else {
            2
        };
        (current_page + step).min(last_idx)
    } else if single_cover && current_page == 1 {
        0
    } else {
        let step = if current_is_wide { 1 } else { 2 };
        current_page.saturating_sub(step)
    }
}
