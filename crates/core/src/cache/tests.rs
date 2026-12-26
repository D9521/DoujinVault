use super::*;
use crate::archive::PagePayload;
use crate::model::{ReaderResizeFilter, ReaderSharpenLevel, ThumbQualityPreset, ViewMode};

#[test]
fn simd_prescale_downscales_high_res_image_and_preserves_aspect() {
    let src_w = 3000;
    let src_h = 4200;
    let pixels = vec![128u8; (src_w * src_h * 4) as usize];

    let target_w = compute_prescale_width(1280, 1.0, 1.0);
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

    assert!(webp_bytes.len() > 12);
    assert_eq!(&webp_bytes[0..4], b"RIFF");
    assert_eq!(&webp_bytes[8..12], b"WEBP");

    let decoded = decode_and_prescale(PagePayload::Encoded(webp_bytes), 0)
        .expect("WebP decode should succeed");
    assert_eq!(decoded.width, 360);
    assert_eq!(decoded.height, 480);
}

#[test]
fn hidpi_target_width_helpers_scale_and_clamp_properly() {
    assert_eq!(compute_grid_thumb_decode_width(220, 1.0), 220);
    assert_eq!(compute_grid_thumb_decode_width(220, 1.25), 275);
    assert_eq!(compute_grid_thumb_decode_width(220, 1.5), 330);
    assert_eq!(compute_grid_thumb_decode_width(220, 2.0), 440);
    assert_eq!(
        compute_grid_thumb_decode_width(320, 3.0),
        GRID_THUMB_MAX_WIDTH
    );
    assert_eq!(
        compute_grid_thumb_decode_width(140, 1.0),
        GRID_THUMB_MIN_WIDTH
    );

    assert_eq!(compute_detail_page_thumb_width(190, 1.0), 220);
    assert_eq!(compute_detail_page_thumb_width(190, 1.5), 285);
    assert_eq!(compute_detail_page_thumb_width(190, 2.0), 380);
    assert_eq!(
        compute_detail_page_thumb_width(300, 3.0),
        DETAIL_PAGE_THUMB_MAX_WIDTH
    );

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
    let (src_w, src_h) = (1200, 1680);
    let (vp_w, vp_h) = (1360.0, 860.0);

    for dpi in [1.0_f32, 1.25, 1.5, 2.0] {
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
        assert_eq!(dp.target_phys_h, (vp_h * dpi).round() as u32);
        assert_eq!(dp.target_phys_w, ((vp_h / 1.4) * dpi).round() as u32);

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

    let budget = 16 * 1024 * 1024;
    let (cw, ch) = cap_render_dims_for_budget(4000, 5600, budget);
    assert!((cw as usize) * (ch as usize) * 4 <= budget);
    assert!(cw < 4000 && ch < 5600);
}

#[test]
fn manga_sharpen_enhances_edges_preserves_alpha_and_never_panics_on_edge_cases() {
    for (w, h, len) in [(0, 0, 0), (1, 1, 4), (2, 2, 16), (10, 10, 8)] {
        let mut buf = vec![128u8; len];
        apply_manga_sharpen_rgba(w, h, &mut buf, ReaderSharpenLevel::Medium);
    }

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
            base[idx + 3] = 200u8;
        }
    }

    let mut off_buf = base.clone();
    apply_manga_sharpen_rgba(w, h, &mut off_buf, ReaderSharpenLevel::Off);
    assert_eq!(off_buf, base, "Off sharpen must be an exact no-op");

    let mut light_buf = base.clone();
    apply_manga_sharpen_rgba(w, h, &mut light_buf, ReaderSharpenLevel::Light);

    let mut med_buf = base.clone();
    apply_manga_sharpen_rgba(w, h, &mut med_buf, ReaderSharpenLevel::Medium);

    let line_idx = ((8 * w + 8) * 4) as usize;
    assert!(light_buf[line_idx] < base[line_idx]);
    assert!(med_buf[line_idx] <= light_buf[line_idx]);

    let flat_idx = ((8 * w + 2) * 4) as usize;
    assert_eq!(light_buf[flat_idx], base[flat_idx]);
    assert_eq!(med_buf[flat_idx], base[flat_idx]);

    for px in med_buf.as_chunks::<4>().0 {
        assert_eq!(px[3], 200u8);
    }
}
