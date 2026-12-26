//! Pure-logic wheel scrolling + edge-latch page-flip state machine.

use crate::model::EdgeSensitivity;

const SCROLL_EPSILON: f32 = 0.5;
const FIT_DIRECT_COOLDOWN_MS: u64 = 80;
const DEFAULT_PIXELS_PER_TICK: f32 = 120.0;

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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ScrollDirection {
    Down,
    Up,
}

impl ScrollDirection {
    fn edge_feedback(self) -> EdgeFeedback {
        match self {
            Self::Down => EdgeFeedback::BottomHint,
            Self::Up => EdgeFeedback::TopHint,
        }
    }

    fn make_latch(self, latched_at_ms: u64, accum_ticks: f32) -> EdgeLatchState {
        match self {
            Self::Down => EdgeLatchState::LatchedBottom {
                latched_at_ms,
                accum_ticks,
            },
            Self::Up => EdgeLatchState::LatchedTop {
                latched_at_ms,
                accum_ticks,
            },
        }
    }

    fn matching_latch(self, state: EdgeLatchState) -> Option<(u64, f32)> {
        match (self, state) {
            (
                Self::Down,
                EdgeLatchState::LatchedBottom {
                    latched_at_ms,
                    accum_ticks,
                },
            )
            | (
                Self::Up,
                EdgeLatchState::LatchedTop {
                    latched_at_ms,
                    accum_ticks,
                },
            ) => Some((latched_at_ms, accum_ticks)),
            _ => None,
        }
    }

    fn flip_action(self) -> NavAction {
        match self {
            Self::Down => NavAction::NextPage {
                anchor: ScrollAnchor::Top,
            },
            Self::Up => NavAction::PrevPage {
                anchor: ScrollAnchor::Bottom,
            },
        }
    }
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

    /// Handle a vertical mouse wheel event (`delta_ticks > 0` = down, `< 0` = up).
    pub fn on_wheel(
        &mut self,
        delta_ticks: f32,
        metrics: ViewportMetrics,
        now_ms: u64,
    ) -> NavAction {
        if !delta_ticks.is_finite() || delta_ticks.abs() < 1e-4 {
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
            self.handle_scrollable_wheel(ScrollDirection::Down, delta_ticks, max_y, now_ms)
        } else {
            self.handle_scrollable_wheel(ScrollDirection::Up, -delta_ticks, max_y, now_ms)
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

    fn handle_scrollable_wheel(
        &mut self,
        dir: ScrollDirection,
        ticks: f32,
        max_y: f32,
        now_ms: u64,
    ) -> NavAction {
        // Reversing direction immediately cancels any opposite-edge latch.
        if dir.matching_latch(self.latch).is_none() {
            self.latch = EdgeLatchState::Idle;
        }

        let (at_edge, edge_y, next_y) = match dir {
            ScrollDirection::Down => (
                (max_y - self.scroll_y) <= SCROLL_EPSILON,
                max_y,
                (self.scroll_y + ticks * self.pixels_per_tick).min(max_y),
            ),
            ScrollDirection::Up => (
                self.scroll_y <= SCROLL_EPSILON,
                0.0,
                (self.scroll_y - ticks * self.pixels_per_tick).max(0.0),
            ),
        };

        if !at_edge {
            return self.scroll_toward_edge(dir, next_y, edge_y, now_ms);
        }
        self.advance_edge_latch(dir, ticks, now_ms)
    }

    fn scroll_toward_edge(
        &mut self,
        dir: ScrollDirection,
        next_y: f32,
        edge_y: f32,
        now_ms: u64,
    ) -> NavAction {
        self.scroll_y = next_y;
        let hit_edge = (edge_y - next_y).abs() <= SCROLL_EPSILON;
        if !hit_edge {
            return NavAction::ScrollTo {
                scroll_y: self.scroll_y,
                feedback: EdgeFeedback::None,
            };
        }
        self.scroll_y = edge_y;
        if self.sensitivity == EdgeSensitivity::Disabled {
            self.latch = EdgeLatchState::Idle;
            return NavAction::ScrollTo {
                scroll_y: self.scroll_y,
                feedback: EdgeFeedback::None,
            };
        }
        self.latch = dir.make_latch(now_ms, 0.0);
        NavAction::ScrollTo {
            scroll_y: self.scroll_y,
            feedback: dir.edge_feedback(),
        }
    }

    fn advance_edge_latch(&mut self, dir: ScrollDirection, ticks: f32, now_ms: u64) -> NavAction {
        let Some((pause_ms, accum_threshold)) = self.latch_thresholds() else {
            self.latch = EdgeLatchState::Idle;
            return NavAction::NoOp {
                feedback: EdgeFeedback::None,
            };
        };

        let Some((latched_at_ms, accum_ticks)) = dir.matching_latch(self.latch) else {
            self.latch = dir.make_latch(now_ms, 0.0);
            return NavAction::NoOp {
                feedback: dir.edge_feedback(),
            };
        };

        let elapsed = now_ms.saturating_sub(latched_at_ms);
        let new_accum = accum_ticks + ticks;
        if elapsed >= pause_ms || new_accum >= accum_threshold {
            self.latch = EdgeLatchState::Idle;
            if dir == ScrollDirection::Down {
                self.scroll_y = 0.0;
            }
            dir.flip_action()
        } else {
            self.latch = dir.make_latch(latched_at_ms, new_accum);
            NavAction::NoOp {
                feedback: dir.edge_feedback(),
            }
        }
    }
}
