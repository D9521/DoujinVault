//! Integration tests for `PageCache` byte cap and 1:1 reader render pipeline.

mod common;

use common::{make_solid_png, write_cbz};
use doujinvault_core::archive::open_book;
use doujinvault_core::cache::{
    DecodedImage, PageCache, ReaderRenderConfig, compute_prescale_width, decode_and_render_page,
};
use doujinvault_core::model::{ReaderResizeFilter, ReaderSharpenLevel, ViewMode};
use tempfile::TempDir;

#[test]
fn page_cache_stays_bounded_across_200_high_res_prescaled_pages_and_clears_to_zero() {
    let cap_bytes = 256 * 1024 * 1024;
    let mut cache = PageCache::new(cap_bytes);
    let target_w = compute_prescale_width(1280, 1.0, 1.0);

    let page_w = target_w;
    let page_h = 2240u32;
    let mut peak_bytes = 0usize;

    for idx in 0..200_usize {
        let img =
            DecodedImage::from_rgba(page_w, page_h, vec![0u8; (page_w * page_h * 4) as usize]);
        cache.insert(idx, img, Some(idx));
        peak_bytes = peak_bytes.max(cache.current_bytes());
        assert!(
            cache.current_bytes() <= cap_bytes,
            "PageCache exceeded cap at page {idx}: {} > {}",
            cache.current_bytes(),
            cap_bytes
        );
    }

    assert!(peak_bytes > 200 * 1024 * 1024 && peak_bytes <= cap_bytes);
    cache.clear();
    assert_eq!(cache.current_bytes(), 0);
    assert!(cache.is_empty());
}

#[test]
fn reader_1to1_render_pipeline_handles_cbz_downscale_upscale_and_cache_spec_changes() {
    let tmp = TempDir::new().unwrap();
    let cbz_path = tmp.path().join("quality_test.cbz");

    let hi_png = make_solid_png(2400, 3360, [220, 220, 220, 255]);
    let lo_png = make_solid_png(640, 896, [200, 200, 200, 255]);
    write_cbz(&cbz_path, &[("01.png", &hi_png), ("02.png", &lo_png)]);

    let mut book = open_book(&cbz_path).expect("open test cbz");
    let mut cache = PageCache::new(64 * 1024 * 1024);
    let max_page_bytes = cache.max_bytes() / 3;

    let cfg_fh = ReaderRenderConfig::new(
        1280.0,
        800.0,
        1.25,
        ViewMode::FitHeight,
        1.0,
        true,
        ReaderResizeFilter::Lanczos3,
        true,
        ReaderSharpenLevel::Light,
    );
    let (p0, k0) = decode_and_render_page(
        book.load_page(0, 0, 0).unwrap(),
        cfg_fh,
        false,
        max_page_bytes,
    )
    .expect("render hi-res page");
    assert_eq!((p0.width, p0.height), (714, 1000));
    assert_eq!((k0.source_width, k0.source_height), (2400, 3360));
    assert_eq!(k0.filter, ReaderResizeFilter::Lanczos3);
    assert_eq!(k0.sharpen, ReaderSharpenLevel::Light);
    cache.insert_with_key(0, p0, k0, Some(0));

    let (p1, k1) = decode_and_render_page(
        book.load_page(1, 0, 0).unwrap(),
        cfg_fh,
        false,
        max_page_bytes,
    )
    .expect("upscale lo-res page");
    assert_eq!((p1.width, p1.height), (714, 1000));
    cache.insert_with_key(1, p1, k1, Some(0));
    assert!(cache.contains_matching_config(0, cfg_fh.signature_hash(), Some(false)));

    let cfg_mitchell = ReaderRenderConfig {
        filter: ReaderResizeFilter::Mitchell,
        ..cfg_fh
    };
    assert!(!cache.contains_matching_config(0, cfg_mitchell.signature_hash(), Some(false)));

    let cfg_dp = ReaderRenderConfig::new(
        1360.0,
        860.0,
        1.5,
        ViewMode::DoublePageRtl,
        1.0,
        true,
        ReaderResizeFilter::Mitchell,
        true,
        ReaderSharpenLevel::Off,
    );
    let (p0_dp, k0_dp) = decode_and_render_page(
        book.load_page(0, 0, 0).unwrap(),
        cfg_dp,
        true,
        max_page_bytes,
    )
    .expect("render double page");
    assert_eq!(p0_dp.height, 1290);
    assert_eq!(p0_dp.width, 921);
    assert!(k0_dp.is_double_spread);
    cache.insert_with_key(0, p0_dp, k0_dp, Some(0));
    assert!(cache.current_bytes() <= cache.max_bytes());

    cache.clear();
    assert_eq!(cache.current_bytes(), 0);
}
