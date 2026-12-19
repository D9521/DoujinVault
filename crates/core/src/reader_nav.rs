//! Pure-logic wheel scrolling + edge-latch page-flip state machine.
//!
//! Zero UI or system-clock dependencies: callers inject monotonic timestamps
//! (`now_ms: u64`), making every state transition 100% deterministic and testable.

use crate::cache::VERTICAL_STRIP_MAX_WIDTH_PX;
use crate::model::EdgeSensitivity;

const SCROLL_EPSILON: f32 = 0.5;
const FIT_DIRECT_COOLDOWN_MS: u64 = 80;
const DEFAULT_PIXELS_PER_TICK: f32 = 120.0;

/// Fallback height/width aspect ratio for undecoded pages in `ViewMode::VerticalStrip`.
pub const DEFAULT_STRIP_ASPECT_RATIO: f32 = 1.42;
/// Minimum logical row height in `ViewMode::VerticalStrip` (must match `reader.slint`).
pub const STRIP_MIN_ROW_HEIGHT_PX: f32 = 400.0;
/// Maximum probe offset from top of viewport when mapping scroll Y to active page.
/// Strictly smaller than `STRIP_MIN_ROW_HEIGHT_PX` so jumping to the top of any page
/// always resolves back to that exact page.
const STRIP_PAGE_PROBE_MAX_PX: f32 = 300.0;

#[derive(Debug, Clone, Copy, PartialEq)]
pub struct ViewportMetrics {
    pub content_height: f32,
    pub viewport_height: f32,
}

impl ViewportMetrics {
    pub fn new(content_height: f32, viewport_height: f32) -> Self {
        Self {
            content_height: content_height.max(0.0),
            viewport_height: viewport_height.max(0.0),
        }
    }

    pub fn max_scroll_y(self) -> f32 {
        (self.content_height - self.viewport_height).max(0.0)
    }

    pub fn is_scrollable(self) -> bool {
        self.max_scroll_y() > SCROLL_EPSILON
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ScrollAnchor {
    Top,
    Bottom,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EdgeFeedback {
    None,
    BottomHint,
    TopHint,
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum EdgeLatchState {
    Idle,
    LatchedBottom {
        latched_at_ms: u64,
        accum_ticks: f32,
    },
    LatchedTop {
        latched_at_ms: u64,
        accum_ticks: f32,
    },
}

#[derive(Debug, Clone, Copy, PartialEq)]
pub enum NavAction {
    ScrollTo {
        scroll_y: f32,
        feedback: EdgeFeedback,
    },
    NextPage {
        anchor: ScrollAnchor,
    },
    PrevPage {
        anchor: ScrollAnchor,
    },
    NoOp {
        feedback: EdgeFeedback,
    },
}

#[derive(Debug, Clone)]
pub struct ReaderNavigator {
    scroll_y: f32,
    latch: EdgeLatchState,
    sensitivity: EdgeSensitivity,
    pixels_per_tick: f32,
    last_direct_flip_ms: Option<u64>,
}

impl Default for ReaderNavigator {
    fn default() -> Self {
        Self::new(EdgeSensitivity::Standard)
    }
}

impl ReaderNavigator {
    pub fn new(sensitivity: EdgeSensitivity) -> Self {
        Self {
            scroll_y: 0.0,
            latch: EdgeLatchState::Idle,
            sensitivity,
            pixels_per_tick: DEFAULT_PIXELS_PER_TICK,
            last_direct_flip_ms: None,
        }
    }

    pub fn with_pixels_per_tick(mut self, pixels_per_tick: f32) -> Self {
        self.pixels_per_tick = pixels_per_tick.max(1.0);
        self
    }

    pub fn set_sensitivity(&mut self, sensitivity: EdgeSensitivity) {
        self.sensitivity = sensitivity;
    }

    pub fn scroll_y(&self) -> f32 {
        self.scroll_y
    }

    pub fn latch_state(&self) -> EdgeLatchState {
        self.latch
    }

    pub fn edge_feedback(&self) -> EdgeFeedback {
        match self.latch {
            EdgeLatchState::Idle => EdgeFeedback::None,
            EdgeLatchState::LatchedBottom { .. } => EdgeFeedback::BottomHint,
            EdgeLatchState::LatchedTop { .. } => EdgeFeedback::TopHint,
        }
    }

    /// Call after switching to a new page and measuring its layout.
    pub fn apply_page_anchor(&mut self, anchor: ScrollAnchor, metrics: ViewportMetrics) {
        self.latch = EdgeLatchState::Idle;
        self.scroll_y = match anchor {
            ScrollAnchor::Top => 0.0,
            ScrollAnchor::Bottom => metrics.max_scroll_y(),
        };
    }

    /// Call after dragging/panning or zooming manually so latch state stays consistent.
    pub fn set_scroll_y(&mut self, scroll_y: f32, metrics: ViewportMetrics) {
        self.scroll_y = scroll_y.clamp(0.0, metrics.max_scroll_y());
        self.latch = EdgeLatchState::Idle;
    }

    /// Keyboard next page: always resets latch and lands at top.
    pub fn flip_next_key(&mut self) -> NavAction {
        self.latch = EdgeLatchState::Idle;
        self.scroll_y = 0.0;
        NavAction::NextPage {
            anchor: ScrollAnchor::Top,
        }
    }

    /// Keyboard previous page: always resets latch and lands at top.
    pub fn flip_prev_key(&mut self) -> NavAction {
        self.latch = EdgeLatchState::Idle;
        self.scroll_y = 0.0;
        NavAction::PrevPage {
            anchor: ScrollAnchor::Top,
        }
    }

    /// Handle a vertical mouse wheel event.
    ///
    /// Convention:
    /// - `delta_ticks > 0.0`: scroll down (toward bottom / next page)
    /// - `delta_ticks < 0.0`: scroll up (toward top / previous page)
    pub fn on_wheel(
        &mut self,
        delta_ticks: f32,
        metrics: ViewportMetrics,
        now_ms: u64,
    ) -> NavAction {
        if delta_ticks.abs() < 1e-4 {
            return NavAction::NoOp {
                feedback: self.edge_feedback(),
            };
        }

        if !metrics.is_scrollable() {
            return self.handle_non_scrollable_wheel(delta_ticks, now_ms);
        }

        let max_y = metrics.max_scroll_y();
        self.scroll_y = self.scroll_y.clamp(0.0, max_y);

        if delta_ticks > 0.0 {
            self.handle_scroll_down(delta_ticks, max_y, now_ms)
        } else {
            self.handle_scroll_up(-delta_ticks, max_y, now_ms)
        }
    }

    fn latch_thresholds(&self) -> Option<(u64, f32)> {
        match self.sensitivity {
            EdgeSensitivity::Standard => Some((150, 1.0)),
            EdgeSensitivity::Sensitive => Some((90, 0.6)),
            EdgeSensitivity::Disabled => None,
        }
    }

    fn handle_non_scrollable_wheel(&mut self, delta_ticks: f32, now_ms: u64) -> NavAction {
        self.latch = EdgeLatchState::Idle;
        self.scroll_y = 0.0;
        if self.sensitivity == EdgeSensitivity::Disabled {
            return NavAction::NoOp {
                feedback: EdgeFeedback::None,
            };
        }
        if let Some(last) = self.last_direct_flip_ms
            && now_ms.saturating_sub(last) < FIT_DIRECT_COOLDOWN_MS
        {
            return NavAction::NoOp {
                feedback: EdgeFeedback::None,
            };
        }

        self.last_direct_flip_ms = Some(now_ms);
        if delta_ticks > 0.0 {
            NavAction::NextPage {
                anchor: ScrollAnchor::Top,
            }
        } else {
            NavAction::PrevPage {
                anchor: ScrollAnchor::Top,
            }
        }
    }

    fn handle_scroll_down(&mut self, down_ticks: f32, max_y: f32, now_ms: u64) -> NavAction {
        let delta_px = down_ticks * self.pixels_per_tick;

        // If we were latched at the top, downward scrolling cancels top latch immediately.
        if matches!(self.latch, EdgeLatchState::LatchedTop { .. }) {
            self.latch = EdgeLatchState::Idle;
        }

        let at_bottom = (max_y - self.scroll_y) <= SCROLL_EPSILON;
        if !at_bottom {
            let next_y = (self.scroll_y + delta_px).min(max_y);
            self.scroll_y = next_y;
            if (max_y - next_y) <= SCROLL_EPSILON {
                self.scroll_y = max_y;
                if self.sensitivity == EdgeSensitivity::Disabled {
                    self.latch = EdgeLatchState::Idle;
                    return NavAction::ScrollTo {
                        scroll_y: self.scroll_y,
                        feedback: EdgeFeedback::None,
                    };
                }
                // Reached bottom on this tick: swallow remainder and latch to prevent accidental flip.
                self.latch = EdgeLatchState::LatchedBottom {
                    latched_at_ms: now_ms,
                    accum_ticks: 0.0,
                };
                return NavAction::ScrollTo {
                    scroll_y: self.scroll_y,
                    feedback: EdgeFeedback::BottomHint,
                };
            }
            return NavAction::ScrollTo {
                scroll_y: self.scroll_y,
                feedback: EdgeFeedback::None,
            };
        }

        // Already at bottom edge.
        let Some((pause_ms, accum_threshold)) = self.latch_thresholds() else {
            self.latch = EdgeLatchState::Idle;
            return NavAction::NoOp {
                feedback: EdgeFeedback::None,
            };
        };
        match self.latch {
            EdgeLatchState::LatchedBottom {
                latched_at_ms,
                accum_ticks,
            } => {
                let elapsed = now_ms.saturating_sub(latched_at_ms);
                let new_accum = accum_ticks + down_ticks;
                if elapsed >= pause_ms || new_accum >= accum_threshold {
                    self.latch = EdgeLatchState::Idle;
                    self.scroll_y = 0.0;
                    NavAction::NextPage {
                        anchor: ScrollAnchor::Top,
                    }
                } else {
                    self.latch = EdgeLatchState::LatchedBottom {
                        latched_at_ms,
                        accum_ticks: new_accum,
                    };
                    NavAction::NoOp {
                        feedback: EdgeFeedback::BottomHint,
                    }
                }
            }
            EdgeLatchState::Idle | EdgeLatchState::LatchedTop { .. } => {
                self.latch = EdgeLatchState::LatchedBottom {
                    latched_at_ms: now_ms,
                    accum_ticks: 0.0,
                };
                NavAction::NoOp {
                    feedback: EdgeFeedback::BottomHint,
                }
            }
        }
    }

    fn handle_scroll_up(&mut self, up_ticks: f32, _max_y: f32, now_ms: u64) -> NavAction {
        let delta_px = up_ticks * self.pixels_per_tick;

        // If we were latched at the bottom, upward scrolling cancels bottom latch immediately.
        if matches!(self.latch, EdgeLatchState::LatchedBottom { .. }) {
            self.latch = EdgeLatchState::Idle;
        }

        let at_top = self.scroll_y <= SCROLL_EPSILON;
        if !at_top {
            let next_y = (self.scroll_y - delta_px).max(0.0);
            self.scroll_y = next_y;
            if next_y <= SCROLL_EPSILON {
                self.scroll_y = 0.0;
                if self.sensitivity == EdgeSensitivity::Disabled {
                    self.latch = EdgeLatchState::Idle;
                    return NavAction::ScrollTo {
                        scroll_y: 0.0,
                        feedback: EdgeFeedback::None,
                    };
                }
                self.latch = EdgeLatchState::LatchedTop {
                    latched_at_ms: now_ms,
                    accum_ticks: 0.0,
                };
                return NavAction::ScrollTo {
                    scroll_y: 0.0,
                    feedback: EdgeFeedback::TopHint,
                };
            }
            return NavAction::ScrollTo {
                scroll_y: self.scroll_y,
                feedback: EdgeFeedback::None,
            };
        }

        // Already at top edge.
        let Some((pause_ms, accum_threshold)) = self.latch_thresholds() else {
            self.latch = EdgeLatchState::Idle;
            return NavAction::NoOp {
                feedback: EdgeFeedback::None,
            };
        };
        match self.latch {
            EdgeLatchState::LatchedTop {
                latched_at_ms,
                accum_ticks,
            } => {
                let elapsed = now_ms.saturating_sub(latched_at_ms);
                let new_accum = accum_ticks + up_ticks;
                if elapsed >= pause_ms || new_accum >= accum_threshold {
                    self.latch = EdgeLatchState::Idle;
                    NavAction::PrevPage {
                        anchor: ScrollAnchor::Bottom,
                    }
                } else {
                    self.latch = EdgeLatchState::LatchedTop {
                        latched_at_ms,
                        accum_ticks: new_accum,
                    };
                    NavAction::NoOp {
                        feedback: EdgeFeedback::TopHint,
                    }
                }
            }
            EdgeLatchState::Idle | EdgeLatchState::LatchedBottom { .. } => {
                self.latch = EdgeLatchState::LatchedTop {
                    latched_at_ms: now_ms,
                    accum_ticks: 0.0,
                };
                NavAction::NoOp {
                    feedback: EdgeFeedback::TopHint,
                }
            }
        }
    }
}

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
    if single_cover && current_page == 0 {
        return false;
    }
    true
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

/// Compute the exact logical row height (in logical px) of a single page in `ViewMode::VerticalStrip`.
///
/// Mirrors `crates/app/ui/reader.slint` 100%:
/// `max(400.0, round(min(viewport_w, 1100.0) * aspect_ratio * max(dpi_scale, 0.5)) / max(dpi_scale, 0.5))`.
pub fn compute_strip_row_height(viewport_w: f32, dpi_scale: f32, aspect_ratio: f32) -> f32 {
    let vp_w = if viewport_w.is_finite() {
        viewport_w.max(0.0)
    } else {
        0.0
    };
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
    let content_w = vp_w.min(VERTICAL_STRIP_MAX_WIDTH_PX);
    let snapped_h = (content_w * ar * dpi).round() / dpi;
    snapped_h.max(STRIP_MIN_ROW_HEIGHT_PX)
}

/// Compute the cumulative logical Y offset (in logical px) of the top of `page_index`
/// in `ViewMode::VerticalStrip`. Any page missing from `aspect_ratios` falls back to
/// `DEFAULT_STRIP_ASPECT_RATIO` (`1.42`).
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
pub fn compute_strip_total_height(
    aspect_ratios: &[f32],
    viewport_w: f32,
    dpi_scale: f32,
) -> f32 {
    compute_strip_page_offset_y(aspect_ratios.len(), aspect_ratios, viewport_w, dpi_scale)
}

/// Normalize a virtualized Slint `ListView` scroll offset (`-content_y`) into cumulative
/// logical-pixel coordinates suitable for [`compute_strip_page_at_scroll_y`].
///
/// Slint's virtualized `ListView` computes `content_height = avg_visible_row_height * row_count`
/// and anchors the first visible row `k` at `k * avg_visible_row_height`. Translating through
/// `avg_h = list_content_height / row_count` keeps page tracking exact even when preceding
/// off-screen pages have mixed aspect ratios (e.g. wide spreads).
pub fn map_listview_scroll_y_to_cumulative(
    scroll_y: f32,
    list_content_height: f32,
    aspect_ratios: &[f32],
    viewport_w: f32,
    dpi_scale: f32,
) -> f32 {
    let clamped_y = if scroll_y.is_finite() {
        scroll_y.max(0.0)
    } else {
        0.0
    };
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

/// Logical row height of each 6-column thumbnail row in `DetailView` (must match `detail.slint`).
pub const DETAIL_THUMB_ROW_HEIGHT_PX: f32 = 218.0;
/// Top padding before the first thumbnail row in `DetailView` (must match `detail.slint`).
pub const DETAIL_THUMB_GRID_TOP_PAD_PX: f32 = 8.0;
/// Preload buffer rows above the visible viewport in `DetailView`.
const DETAIL_THUMB_PRELOAD_ABOVE: usize = 2;
/// Preload buffer rows below the visible viewport in `DetailView`.
const DETAIL_THUMB_PRELOAD_BELOW: usize = 3;

/// Compute the inclusive row range `[start_row, end_row]` of `DetailView` page thumbnails
/// that should be decoded/kept warm for the current unified `ScrollView` position.
///
/// Always preloads at least the initial leading rows when the user is still viewing the
/// top metadata section so scrolling down reveals decoded thumbnails immediately, while
/// preventing large books (hundreds of pages) from eagerly decoding off-screen pages.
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
    let clamped_scroll = if scroll_y.is_finite() {
        scroll_y.max(0.0)
    } else {
        0.0
    };
    let clamped_vh = if visible_height.is_finite() {
        visible_height.max(0.0)
    } else {
        0.0
    };
    let clamped_grid_top = if grid_top_y.is_finite() {
        grid_top_y.max(0.0)
    } else {
        0.0
    };

    let rows_origin_y = clamped_grid_top + DETAIL_THUMB_GRID_TOP_PAD_PX;
    let viewport_bottom = clamped_scroll + clamped_vh;
    if viewport_bottom <= rows_origin_y {
        // Thumbnails are still below the fold: eagerly warm the first few rows only.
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
///
/// Uses a probe point at `min(viewport_h / 3.0, 300.0)` below the top of the viewport so:
/// - Natural scrolling transitions when the next page covers ~2/3 of the viewport.
/// - Jumping to `compute_strip_page_offset_y(p, ...)` ALWAYS maps back to `p`, even on
///   minimum-height (`400px`) pages and tall 4K viewports.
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
    let clamped_scroll_y = if scroll_y.is_finite() {
        scroll_y.max(0.0)
    } else {
        0.0
    };
    let clamped_vp_h = if viewport_h.is_finite() {
        viewport_h.max(0.0)
    } else {
        0.0
    };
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

#[cfg(test)]
mod tests {
    use super::*;

    fn tall_page() -> ViewportMetrics {
        // Content 1500px inside 1000px viewport => max_scroll_y = 500px
        ViewportMetrics::new(1500.0, 1000.0)
    }

    fn fit_page() -> ViewportMetrics {
        // Content 900px inside 1000px viewport => non-scrollable
        ViewportMetrics::new(900.0, 1000.0)
    }

    #[test]
    fn scrolls_without_flipping_before_reaching_bottom() {
        let mut nav = ReaderNavigator::new(EdgeSensitivity::Standard).with_pixels_per_tick(150.0);
        let m = tall_page();

        let a1 = nav.on_wheel(1.0, m, 1000);
        assert_eq!(
            a1,
            NavAction::ScrollTo {
                scroll_y: 150.0,
                feedback: EdgeFeedback::None
            }
        );
        assert_eq!(nav.latch_state(), EdgeLatchState::Idle);

        let a2 = nav.on_wheel(1.0, m, 1020);
        assert_eq!(
            a2,
            NavAction::ScrollTo {
                scroll_y: 300.0,
                feedback: EdgeFeedback::None
            }
        );
        assert_eq!(nav.latch_state(), EdgeLatchState::Idle);
    }

    #[test]
    fn hitting_bottom_latches_without_accidental_flip() {
        let mut nav = ReaderNavigator::new(EdgeSensitivity::Standard).with_pixels_per_tick(300.0);
        let m = tall_page();

        let a1 = nav.on_wheel(1.0, m, 1000);
        assert_eq!(
            a1,
            NavAction::ScrollTo {
                scroll_y: 300.0,
                feedback: EdgeFeedback::None
            }
        );

        // Second tick overshoots 500px => clamped to 500px and latched (no flip)
        let a2 = nav.on_wheel(1.0, m, 1020);
        assert_eq!(
            a2,
            NavAction::ScrollTo {
                scroll_y: 500.0,
                feedback: EdgeFeedback::BottomHint
            }
        );
        assert!(matches!(
            nav.latch_state(),
            EdgeLatchState::LatchedBottom {
                latched_at_ms: 1020,
                ..
            }
        ));

        // Immediate minor inertia tick (< 150ms, < 1.0 tick) is absorbed
        let a3 = nav.on_wheel(0.4, m, 1060);
        assert_eq!(
            a3,
            NavAction::NoOp {
                feedback: EdgeFeedback::BottomHint
            }
        );
    }

    #[test]
    fn bottom_latch_flips_after_150ms_pause_and_resets_to_top() {
        let mut nav = ReaderNavigator::new(EdgeSensitivity::Standard).with_pixels_per_tick(600.0);
        let m = tall_page();

        // Hit bottom at t=1000
        let _ = nav.on_wheel(1.0, m, 1000);
        assert_eq!(nav.scroll_y(), 500.0);

        // Wait 150ms => t=1150, scroll down again => NextPage anchored at Top
        let action = nav.on_wheel(0.5, m, 1150);
        assert_eq!(
            action,
            NavAction::NextPage {
                anchor: ScrollAnchor::Top
            }
        );
        assert_eq!(nav.scroll_y(), 0.0);
        assert_eq!(nav.latch_state(), EdgeLatchState::Idle);
    }

    #[test]
    fn bottom_latch_flips_when_accumulated_ticks_reach_threshold() {
        let mut nav = ReaderNavigator::new(EdgeSensitivity::Standard).with_pixels_per_tick(600.0);
        let m = tall_page();

        let _ = nav.on_wheel(1.0, m, 1000);
        // Quick deliberate full wheel notch at bottom within 40ms
        let action = nav.on_wheel(1.0, m, 1040);
        assert_eq!(
            action,
            NavAction::NextPage {
                anchor: ScrollAnchor::Top
            }
        );
    }

    #[test]
    fn top_latch_flips_to_prev_page_anchored_at_bottom() {
        let mut nav = ReaderNavigator::new(EdgeSensitivity::Standard).with_pixels_per_tick(200.0);
        let m = tall_page();
        nav.set_scroll_y(150.0, m);

        // Scroll up reaches top => latches TopHint
        let a1 = nav.on_wheel(-1.0, m, 2000);
        assert_eq!(
            a1,
            NavAction::ScrollTo {
                scroll_y: 0.0,
                feedback: EdgeFeedback::TopHint
            }
        );

        // Immediate small tick absorbed
        let a2 = nav.on_wheel(-0.3, m, 2050);
        assert_eq!(
            a2,
            NavAction::NoOp {
                feedback: EdgeFeedback::TopHint
            }
        );

        // Pause >= 150ms => PrevPage anchored at Bottom
        let a3 = nav.on_wheel(-0.5, m, 2160);
        assert_eq!(
            a3,
            NavAction::PrevPage {
                anchor: ScrollAnchor::Bottom
            }
        );

        // Apply anchor on previous page (e.g. height 1800 in 1000 viewport => max_y = 800)
        nav.apply_page_anchor(ScrollAnchor::Bottom, ViewportMetrics::new(1800.0, 1000.0));
        assert_eq!(nav.scroll_y(), 800.0);
        assert_eq!(nav.latch_state(), EdgeLatchState::Idle);
    }

    #[test]
    fn reversing_direction_cancels_latch_immediately() {
        let mut nav = ReaderNavigator::new(EdgeSensitivity::Standard).with_pixels_per_tick(600.0);
        let m = tall_page();

        let _ = nav.on_wheel(1.0, m, 1000);
        assert!(matches!(
            nav.latch_state(),
            EdgeLatchState::LatchedBottom { .. }
        ));

        let a = nav.on_wheel(-0.2, m, 1050);
        assert_eq!(
            a,
            NavAction::ScrollTo {
                scroll_y: 380.0,
                feedback: EdgeFeedback::None
            }
        );
        assert_eq!(nav.latch_state(), EdgeLatchState::Idle);
    }

    #[test]
    fn non_scrollable_page_flips_directly_with_80ms_cooldown() {
        let mut nav = ReaderNavigator::new(EdgeSensitivity::Standard);
        let m = fit_page();

        assert_eq!(
            nav.on_wheel(1.0, m, 1000),
            NavAction::NextPage {
                anchor: ScrollAnchor::Top
            }
        );
        // Within 80ms => anti-bounce blocks double flip
        assert_eq!(
            nav.on_wheel(1.0, m, 1050),
            NavAction::NoOp {
                feedback: EdgeFeedback::None
            }
        );
        // At >= 80ms => flips normally
        assert_eq!(
            nav.on_wheel(-1.0, m, 1080),
            NavAction::PrevPage {
                anchor: ScrollAnchor::Top
            }
        );
    }

    #[test]
    fn keyboard_flip_always_resets_latch_and_anchors_top() {
        let mut nav = ReaderNavigator::new(EdgeSensitivity::Standard).with_pixels_per_tick(600.0);
        let m = tall_page();
        let _ = nav.on_wheel(1.0, m, 1000);

        assert_eq!(
            nav.flip_prev_key(),
            NavAction::PrevPage {
                anchor: ScrollAnchor::Top
            }
        );
        assert_eq!(nav.latch_state(), EdgeLatchState::Idle);
        assert_eq!(nav.scroll_y(), 0.0);
    }

    #[test]
    fn sensitive_mode_uses_shorter_latch_pause() {
        let mut nav = ReaderNavigator::new(EdgeSensitivity::Sensitive).with_pixels_per_tick(600.0);
        let m = tall_page();
        let _ = nav.on_wheel(1.0, m, 1000);

        // At 95ms: Standard would hold, Sensitive flips
        assert_eq!(
            nav.on_wheel(0.3, m, 1095),
            NavAction::NextPage {
                anchor: ScrollAnchor::Top
            }
        );
    }

    #[test]
    fn disabled_edge_sensitivity_never_flips_on_wheel() {
        let mut nav = ReaderNavigator::new(EdgeSensitivity::Disabled).with_pixels_per_tick(600.0);
        let m = tall_page();

        // Scrolls to bottom cleanly without latching or glowing
        assert_eq!(
            nav.on_wheel(1.0, m, 1000),
            NavAction::ScrollTo {
                scroll_y: 500.0,
                feedback: EdgeFeedback::None
            }
        );
        // Further downward wheel at bottom never flips
        assert_eq!(
            nav.on_wheel(2.0, m, 2000),
            NavAction::NoOp {
                feedback: EdgeFeedback::None
            }
        );
        // Non-scrollable page also never flips via wheel when Disabled
        assert_eq!(
            nav.on_wheel(1.0, fit_page(), 3000),
            NavAction::NoOp {
                feedback: EdgeFeedback::None
            }
        );
    }

    #[test]
    fn double_page_single_cover_keeps_cover_solo_and_pairs_following_pages() {
        // single_cover = true: page 0 solo, then (1,2), (3,4)...
        assert!(!should_show_double_spread(0, 10, false, true));
        assert!(should_show_double_spread(1, 10, false, true));
        assert!(!should_show_double_spread(1, 10, true, true));
        assert_eq!(compute_double_page_target(0, 10, false, true, true), 1);
        assert_eq!(compute_double_page_target(1, 10, false, true, true), 3);
        assert_eq!(compute_double_page_target(1, 10, false, true, false), 0);
        assert_eq!(compute_double_page_target(3, 10, false, true, false), 1);

        // single_cover = false: page 0 pairs with 1 -> (0,1), (2,3)...
        assert!(should_show_double_spread(0, 10, false, false));
        assert_eq!(compute_double_page_target(0, 10, false, false, true), 2);
        assert_eq!(compute_double_page_target(2, 10, false, false, false), 0);
    }

    #[test]
    fn strip_row_height_matches_slint_formula_across_widths_and_dpi() {
        // Viewport > 1100px clamps content width to 1100px
        assert_eq!(compute_strip_row_height(1360.0, 1.0, 1.42), 1562.0);
        assert_eq!(compute_strip_row_height(1920.0, 1.0, 1.42), 1562.0);

        // Viewport < 1100px uses exact viewport width
        assert_eq!(compute_strip_row_height(800.0, 1.0, 1.42), 1136.0);

        // DPI 125%, 150%, 200% physical-pixel snapping
        // 1100 * 1.42 * 1.25 = 1952.5 -> round = 1953 -> / 1.25 = 1562.4
        assert!((compute_strip_row_height(1360.0, 1.25, 1.42) - 1562.4).abs() < 1e-4);
        // 800 * 1.41 * 1.5 = 1692.0 -> round = 1692 -> / 1.5 = 1128.0
        assert!((compute_strip_row_height(800.0, 1.5, 1.41) - 1128.0).abs() < 1e-4);
        // 801 * 1.42 * 2.0 = 2274.84 -> round = 2275 -> / 2.0 = 1137.5
        assert!((compute_strip_row_height(801.0, 2.0, 1.42) - 1137.5).abs() < 1e-4);

        // Very wide spread (short height) clamps to 400px minimum
        assert_eq!(compute_strip_row_height(800.0, 1.0, 0.3), 400.0);
        // Invalid/zero aspect ratio falls back to 1.42
        assert_eq!(compute_strip_row_height(1360.0, 1.0, 0.0), 1562.0);
        assert_eq!(compute_strip_row_height(1360.0, 1.0, f32::NAN), 1562.0);
    }

    #[test]
    fn strip_page_offset_y_accumulates_mixed_aspects_and_defaults() {
        // Default 1.42 for 10 pages at 1360px / 100% DPI => 10 * 1562 = 15620
        assert_eq!(compute_strip_page_offset_y(0, &[], 1360.0, 1.0), 0.0);
        assert_eq!(compute_strip_page_offset_y(10, &[], 1360.0, 1.0), 15620.0);

        // Mixed aspect ratios: portrait (1.5 -> 1650), wide spread (0.7 -> 770), ultra-wide (0.2 -> 400 min), default (1.42 -> 1562)
        let ratios = [1.5_f32, 0.7, 0.2, 1.42];
        assert_eq!(compute_strip_page_offset_y(0, &ratios, 1360.0, 1.0), 0.0);
        assert_eq!(compute_strip_page_offset_y(1, &ratios, 1360.0, 1.0), 1650.0);
        assert_eq!(
            compute_strip_page_offset_y(2, &ratios, 1360.0, 1.0),
            1650.0 + 770.0
        );
        assert_eq!(
            compute_strip_page_offset_y(3, &ratios, 1360.0, 1.0),
            1650.0 + 770.0 + 400.0
        );
        assert_eq!(
            compute_strip_total_height(&ratios, 1360.0, 1.0),
            1650.0 + 770.0 + 400.0 + 1562.0
        );
    }

    #[test]
    fn strip_page_at_scroll_y_roundtrips_all_pages_and_boundaries() {
        let ratios = vec![
            1.42, 0.25, 1.50, 0.72, 1.42, 1.80, 0.30, 1.42, 1.42, 1.42, 1.35, 1.42,
        ];
        // Test across standard, compact, and tall 4K viewports and multiple DPI scales
        for &(vp_w, vp_h, dpi) in &[
            (1360.0_f32, 860.0_f32, 1.0_f32),
            (960.0, 620.0, 1.25),
            (1920.0, 1500.0, 1.5),
            (800.0, 1200.0, 2.0),
        ] {
            for p in 0..ratios.len() {
                let off = compute_strip_page_offset_y(p, &ratios, vp_w, dpi);
                let resolved = compute_strip_page_at_scroll_y(off, vp_h, &ratios, vp_w, dpi);
                assert_eq!(
                    resolved, p,
                    "offset roundtrip failed for page {p} at ({vp_w}x{vp_h} @{dpi})"
                );
            }
            // Negative / zero scroll always resolves to page 0
            assert_eq!(
                compute_strip_page_at_scroll_y(-50.0, vp_h, &ratios, vp_w, dpi),
                0
            );
            assert_eq!(
                compute_strip_page_at_scroll_y(0.0, vp_h, &ratios, vp_w, dpi),
                0
            );
            // Beyond end always clamps to last page
            let total = compute_strip_total_height(&ratios, vp_w, dpi);
            assert_eq!(
                compute_strip_page_at_scroll_y(total + 500.0, vp_h, &ratios, vp_w, dpi),
                ratios.len() - 1
            );
        }

        // Empty slice safely returns 0
        assert_eq!(
            compute_strip_page_at_scroll_y(500.0, 860.0, &[], 1360.0, 1.0),
            0
        );
    }

    #[test]
    fn listview_scroll_y_maps_accurately_with_heterogeneous_offscreen_pages() {
        // 20 pages where P.5 (idx 4) and P.10 (idx 9) are wide spreads (0.70 -> 770px)
        // and all others are 1.42 -> 1562px.
        let mut ratios = vec![1.42_f32; 20];
        ratios[4] = 0.70;
        ratios[9] = 0.70;

        // When Slint ListView jumps directly to P.11 (idx 10), only row 10 (1562px) is
        // realized, so ListView reports content_height = 20 * 1562 and scroll_y = 10 * 1562.
        let lv_content_h = 20.0 * 1562.0;
        let lv_scroll_y = 10.0 * 1562.0;
        let mapped = map_listview_scroll_y_to_cumulative(lv_scroll_y, lv_content_h, &ratios, 1360.0, 1.0);
        assert_eq!(
            compute_strip_page_at_scroll_y(mapped, 860.0, &ratios, 1360.0, 1.0),
            10
        );

        // When both P.10 (770px) and P.11 (1562px) are visible, avg_h = 1166.
        // Scrolled 600px into P.10 => only 170px of P.10 left at top, 690px of P.11 visible -> P.11.
        let avg_h = (770.0 + 1562.0) * 0.5;
        let lv_content_h_mixed = 20.0 * avg_h;
        let lv_scroll_y_mostly_p11 = 9.0 * avg_h + 600.0;
        let mapped_mostly_p11 = map_listview_scroll_y_to_cumulative(
            lv_scroll_y_mostly_p11,
            lv_content_h_mixed,
            &ratios,
            1360.0,
            1.0,
        );
        assert_eq!(
            compute_strip_page_at_scroll_y(mapped_mostly_p11, 860.0, &ratios, 1360.0, 1.0),
            10
        );

        // Scrolled 100px into P.10 => 670px of P.10 visible -> P.10 (idx 9).
        let lv_scroll_y_p10 = 9.0 * avg_h + 100.0;
        let mapped_p10 = map_listview_scroll_y_to_cumulative(
            lv_scroll_y_p10,
            lv_content_h_mixed,
            &ratios,
            1360.0,
            1.0,
        );
        assert_eq!(
            compute_strip_page_at_scroll_y(mapped_p10, 860.0, &ratios, 1360.0, 1.0),
            9
        );
    }

    #[test]
    fn detail_thumb_visible_rows_tracks_unified_scroll_and_bounds_large_books() {
        // Empty book => None
        assert_eq!(compute_detail_thumb_visible_rows(0.0, 800.0, 620.0, 0), None);

        // Tall metadata (grid starts at 900px, viewport is 800px at scroll_y=0):
        // warms only initial rows 0..=3 instead of all 50 rows of a 300-page book.
        assert_eq!(
            compute_detail_thumb_visible_rows(0.0, 800.0, 900.0, 50),
            Some((0, 3))
        );

        // Normal metadata (grid starts at 560px, viewport 800px at scroll_y=0):
        // bottom of viewport is 232px into grid => row 1 visible => preloads 0..=4.
        assert_eq!(
            compute_detail_thumb_visible_rows(0.0, 800.0, 560.0, 50),
            Some((0, 4))
        );

        // Scrolled deep down into thumbnails (scroll_y=3000, grid_top=560, vh=800):
        // rel_top = 2432 -> row 11, rel_bottom = 3232 -> row 14 => with [-2, +3] buffer = 9..=17.
        assert_eq!(
            compute_detail_thumb_visible_rows(3000.0, 800.0, 560.0, 50),
            Some((9, 17))
        );

        // Near bottom of a 5-row book clamps cleanly to last row 4
        assert_eq!(
            compute_detail_thumb_visible_rows(2000.0, 800.0, 560.0, 5),
            Some((4, 4))
        );
    }
}
