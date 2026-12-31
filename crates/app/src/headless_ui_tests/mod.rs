//! Headless Slint software-renderer visual & behavioral verification harness.

mod readme_shots;
mod scenarios;

use crate::MainWindow;
use doujinvault_core::cache::DecodedImage;
use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
use slint::platform::{Platform, WindowAdapter};
use slint::{PhysicalSize, Rgb8Pixel};
use std::path::{Path, PathBuf};
use std::rc::Rc;

struct HeadlessPlatform {
    window: Rc<MinimalSoftwareWindow>,
}

impl Platform for HeadlessPlatform {
    fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
        Ok(self.window.clone())
    }
}

pub(super) fn write_bmp_rgb(path: &Path, width: u32, height: u32, pixels: &[Rgb8Pixel]) {
    let row_stride = (width as usize * 3).div_ceil(4) * 4;
    let pixel_bytes = row_stride * (height as usize);
    let file_size = 54 + pixel_bytes;
    let mut out = Vec::with_capacity(file_size);
    out.extend_from_slice(b"BM");
    out.extend_from_slice(&(file_size as u32).to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&54u32.to_le_bytes());
    out.extend_from_slice(&40u32.to_le_bytes());
    out.extend_from_slice(&(width as i32).to_le_bytes());
    out.extend_from_slice(&(-(height as i32)).to_le_bytes());
    out.extend_from_slice(&1u16.to_le_bytes());
    out.extend_from_slice(&24u16.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&2835i32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());
    out.extend_from_slice(&0u32.to_le_bytes());

    let pad = row_stride - (width as usize * 3);
    for y in 0..(height as usize) {
        for x in 0..(width as usize) {
            let p = pixels[y * (width as usize) + x];
            out.push(p.b);
            out.push(p.g);
            out.push(p.r);
        }
        out.extend(std::iter::repeat_n(0u8, pad));
    }
    std::fs::write(path, out).expect("write BMP snapshot");
}

pub(super) fn make_solid_page(w: u32, h: u32, r: u8, g: u8, b: u8) -> DecodedImage {
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    for _ in 0..(w * h) {
        rgba.extend_from_slice(&[r, g, b, 255]);
    }
    DecodedImage::from_rgba(w, h, rgba)
}

fn set_gray_px(rgba: &mut [u8], w: u32, h: u32, x: i32, y: i32, val: u8) {
    if x < 0 || y < 0 || (x as u32) >= w || (y as u32) >= h {
        return;
    }
    let idx = (((y as u32) * w + (x as u32)) * 4) as usize;
    rgba[idx] = val;
    rgba[idx + 1] = val;
    rgba[idx + 2] = val;
    rgba[idx + 3] = 255;
}

fn draw_screentone(rgba: &mut [u8], w: u32, h: u32) {
    for y in 120..1100 {
        for x in 100..780 {
            let dot = ((x % 4 == 0 && y % 4 == 0) || (x % 4 == 2 && y % 4 == 2))
                || (y > 600 && (x + y) % 3 == 0);
            if dot {
                set_gray_px(rgba, w, h, x, y, 42);
            }
        }
    }
}

fn draw_panel_and_diagonals(rgba: &mut [u8], w: u32, h: u32) {
    for y in 80..2160 {
        for dx in 0..4 {
            set_gray_px(rgba, w, h, 80 + dx, y, 16);
            set_gray_px(rgba, w, h, w as i32 - 80 - dx, y, 16);
        }
    }
    for x in 80..(w as i32 - 80) {
        for dy in 0..4 {
            set_gray_px(rgba, w, h, x, 80 + dy, 16);
            set_gray_px(rgba, w, h, x, 2160 - dy, 16);
        }
    }
    for k in 0..14 {
        let y0 = 140 + k * 55;
        for x in 820..1500 {
            let iy = ((y0 as f32) + ((x - 820) as f32) * 0.27).round() as i32;
            set_gray_px(rgba, w, h, x, iy, 18);
            set_gray_px(rgba, w, h, x, iy + 1, 18);
        }
    }
}

fn draw_speech_bubble(rgba: &mut [u8], w: u32, h: u32) {
    let (cx, cy, rx, ry) = (1140.0_f32, 1420.0_f32, 310.0_f32, 420.0_f32);
    for y in 950..1900 {
        for x in 780..1500 {
            let dx = (x as f32 - cx) / rx;
            let dy = (y as f32 - cy) / ry;
            let r = (dx * dx + dy * dy).sqrt();
            if r < 1.0 {
                set_gray_px(rgba, w, h, x, y, 255);
            }
            if (r - 1.0).abs() < 0.0085 {
                set_gray_px(rgba, w, h, x, y, 12);
            }
        }
    }
}

fn draw_glyph_box(rgba: &mut [u8], w: u32, h: u32, gx: i32, gy: i32) {
    for t in 0..64 {
        for s in 0..3 {
            set_gray_px(rgba, w, h, gx + t, gy + s, 14);
            set_gray_px(rgba, w, h, gx + t, gy + 64 - s, 14);
            set_gray_px(rgba, w, h, gx + s, gy + t, 14);
            set_gray_px(rgba, w, h, gx + 64 - s, gy + t, 14);
            set_gray_px(rgba, w, h, gx + t, gy + 31 + s, 14);
            set_gray_px(rgba, w, h, gx + 31 + s, gy + t, 14);
            set_gray_px(rgba, w, h, gx + t, gy + (t * 3 / 4) + s, 14);
        }
    }
}

pub(super) fn build_synthetic_manga_page(w: u32, h: u32) -> DecodedImage {
    let mut rgba = vec![248u8; (w * h * 4) as usize];
    draw_screentone(&mut rgba, w, h);
    draw_panel_and_diagonals(&mut rgba, w, h);
    draw_speech_bubble(&mut rgba, w, h);
    for col in 0..4 {
        for row in 0..5 {
            draw_glyph_box(&mut rgba, w, h, 980 + col * 95, 1140 + row * 108);
        }
    }
    DecodedImage::from_rgba(w, h, rgba)
}

pub(super) fn render_window_frame(
    sw: &Rc<MinimalSoftwareWindow>,
    w: u32,
    h: u32,
) -> Vec<Rgb8Pixel> {
    sw.set_size(PhysicalSize::new(w, h));
    sw.request_redraw();
    slint::platform::update_timers_and_animations();
    let mut buf = vec![Rgb8Pixel::new(0, 0, 0); (w as usize) * (h as usize)];
    sw.draw_if_needed(|renderer| {
        renderer.render(&mut buf, w as usize);
    });
    buf
}

pub(super) fn export_zoomed_comparison_sheet(
    out_path: &Path,
    panels: &[&[Rgb8Pixel]],
    frame_w: usize,
    crop: (usize, usize, usize, usize),
    zoom: usize,
) {
    let (_, _, crop_w, crop_h) = crop;
    let gap = 12usize;
    let out_w = panels.len() * crop_w * zoom + (panels.len() - 1) * gap;
    let out_h = crop_h * zoom;
    let mut sheet = vec![Rgb8Pixel::new(224, 72, 104); out_w * out_h];
    for (pi, panel) in panels.iter().enumerate() {
        let x_off = pi * (crop_w * zoom + gap);
        blit_zoomed_crop(&mut sheet, out_w, panel, frame_w, x_off, crop, zoom);
    }
    write_bmp_rgb(out_path, out_w as u32, out_h as u32, &sheet);
}

fn blit_zoomed_crop(
    sheet: &mut [Rgb8Pixel],
    out_w: usize,
    panel: &[Rgb8Pixel],
    frame_w: usize,
    x_off: usize,
    crop: (usize, usize, usize, usize),
    zoom: usize,
) {
    let (crop_x, crop_y, crop_w, crop_h) = crop;
    for cy in 0..crop_h {
        for cx in 0..crop_w {
            let px = panel[(crop_y + cy) * frame_w + (crop_x + cx)];
            for zy in 0..zoom {
                let row_start = (cy * zoom + zy) * out_w + x_off + cx * zoom;
                sheet[row_start..row_start + zoom].fill(px);
            }
        }
    }
}

#[test]
fn headless_settings_tab2_and_reader_1to1_visual_verification() {
    let sw = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
    slint::platform::set_platform(Box::new(HeadlessPlatform { window: sw.clone() }))
        .expect("install headless software platform");

    let ui = MainWindow::new().expect("instantiate MainWindow");
    let out_dir = std::env::var_os("DV_VISUAL_OUT_DIR").map(PathBuf::from);
    if let Some(ref dir) = out_dir {
        std::fs::create_dir_all(dir).expect("create visual output dir");
    }

    let demo_tags = scenarios::verify_settings_and_editor(&ui, &sw, out_dir.as_deref());
    scenarios::verify_reader_1to1_resampling(&ui, &sw, out_dir.as_deref());
    scenarios::verify_vertical_strip_jump(&ui, &sw);
    scenarios::verify_unified_detail_scroll(&ui, &sw, &demo_tags, out_dir.as_deref());
    scenarios::verify_candidate_picker_modal(&ui, &sw, out_dir.as_deref());
    scenarios::verify_v1_1_ux_views(&ui, &sw, out_dir.as_deref());
    if let Some(shots_dir) = std::env::var_os("DV_README_SHOTS_DIR").map(PathBuf::from) {
        std::fs::create_dir_all(&shots_dir).expect("create README screenshots dir");
        readme_shots::export_readme_screenshots(&ui, &sw, &shots_dir);
    }
}
