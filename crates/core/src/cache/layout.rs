//! Viewport layout math, HiDPI width helpers, and 1:1 physical render target configuration.

use crate::model::{ReaderResizeFilter, ReaderSharpenLevel, ViewMode};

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
    pub double_page_offset: u8,
    pub strip_width_px: u32,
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
            double_page_offset: 0,
            strip_width_px: VERTICAL_STRIP_MAX_WIDTH_PX as u32,
            filter,
            upscale_small_pages,
            sharpen,
        }
    }

    pub fn with_double_page_offset(mut self, offset: u8) -> Self {
        self.double_page_offset = u8::from(offset != 0);
        self
    }

    pub fn with_strip_width_px(mut self, width_px: u32) -> Self {
        self.strip_width_px = width_px.clamp(600, 2400);
        self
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
        mix(&mut h, u64::from(self.double_page_offset));
        mix(&mut h, u64::from(self.strip_width_px));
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
            ViewMode::DoublePageRtl if is_double_spread => {
                let slot_w = ((vp_w - DOUBLE_PAGE_GUTTER_PX) * 0.5).max(160.0);
                (
                    ((slot_w * z * dpi).round() as u32).clamp(160, READER_MAX_RENDER_EDGE),
                    ((vp_h * z * dpi).round() as u32).clamp(240, READER_MAX_RENDER_EDGE),
                )
            }
            ViewMode::DoublePageRtl => (
                ((vp_w * z * dpi).round() as u32).clamp(320, READER_MAX_RENDER_EDGE),
                ((vp_h * z * dpi).round() as u32).clamp(240, READER_MAX_RENDER_EDGE),
            ),
            ViewMode::VerticalStrip => (
                ((vp_w.min(self.strip_width_px.clamp(600, 2400) as f32) * z * dpi).round() as u32)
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

fn fit_in_box(max_w: f32, max_h: f32, aspect: f32) -> (f32, f32) {
    let w = max_h / aspect;
    if w > max_w {
        (max_w, max_w * aspect)
    } else {
        (w, max_h)
    }
}

/// Compute exact logical display size and 1:1 physical pixel render target for any reader view mode.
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
    compute_reader_page_layout_with_strip_width(
        src_w,
        src_h,
        viewport_logical_w,
        viewport_logical_h,
        dpi_scale,
        view_mode,
        zoom,
        is_double_spread,
        VERTICAL_STRIP_MAX_WIDTH_PX as u32,
    )
}

/// Variant accepting a custom max logical width (`strip_width_px`) for `ViewMode::VerticalStrip` (`#7`).
#[allow(clippy::too_many_arguments)]
pub fn compute_reader_page_layout_with_strip_width(
    src_w: u32,
    src_h: u32,
    viewport_logical_w: f32,
    viewport_logical_h: f32,
    dpi_scale: f32,
    view_mode: ViewMode,
    zoom: f32,
    is_double_spread: bool,
    strip_width_px: u32,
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
            let (bw, bh) = fit_in_box(vp_w, vp_h, aspect);
            (bw * z, bh * z)
        }
        ViewMode::DoublePageRtl if is_double_spread => {
            let slot_w = ((vp_w - DOUBLE_PAGE_GUTTER_PX) * 0.5).max(160.0);
            let (bw, bh) = fit_in_box(slot_w, vp_h, aspect);
            (bw * z, bh * z)
        }
        ViewMode::DoublePageRtl => {
            let (bw, bh) = fit_in_box(vp_w, vp_h, aspect);
            (bw * z, bh * z)
        }
        ViewMode::VerticalStrip => {
            let max_w = (strip_width_px.clamp(600, 2400) as f32).min(vp_w);
            let w = (max_w * z).min(vp_w * 2.5);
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
    let target_phys_w =
        ((raw_phys_w * clamp_scale).round() as u32).clamp(1, READER_MAX_RENDER_EDGE);
    let target_phys_h =
        ((raw_phys_h * clamp_scale).round() as u32).clamp(1, READER_MAX_RENDER_EDGE);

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
    let raw = (viewport_logical_width.max(320) as f32)
        * dpi_scale.clamp(0.5, 4.0)
        * zoom.clamp(0.25, 4.0)
        * 1.25;
    (raw.round() as u32).clamp(320, 6000)
}

/// Compute HiDPI-aware target decode width for library grid cover cards.
pub fn compute_grid_thumb_decode_width(card_logical_width: u32, dpi_scale: f32) -> u32 {
    let logical = card_logical_width.clamp(140, 420) as f32;
    let scale = dpi_scale.clamp(1.0, 3.0);
    (logical * scale)
        .round()
        .clamp(GRID_THUMB_MIN_WIDTH as f32, GRID_THUMB_MAX_WIDTH as f32) as u32
}

/// Compute HiDPI-aware target decode width for View B page preview thumbnails.
pub fn compute_detail_page_thumb_width(cell_logical_width: u32, dpi_scale: f32) -> u32 {
    let logical = cell_logical_width.clamp(120, 320) as f32;
    let scale = dpi_scale.clamp(1.0, 3.0);
    (logical * scale).round().clamp(
        DETAIL_PAGE_THUMB_MIN_WIDTH as f32,
        DETAIL_PAGE_THUMB_MAX_WIDTH as f32,
    ) as u32
}

/// Compute HiDPI-aware target width for the View B large cover (248x330 logical px).
pub fn compute_detail_cover_width(cover_logical_width: u32, dpi_scale: f32) -> u32 {
    let logical = cover_logical_width.clamp(180, 480) as f32;
    let scale = dpi_scale.clamp(1.0, 3.0);
    (logical * scale * 1.15)
        .round()
        .clamp(DETAIL_COVER_MIN_WIDTH as f32, DETAIL_COVER_MAX_WIDTH as f32) as u32
}
