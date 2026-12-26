use super::*;

fn fake_image(width: u32, height: u32) -> DecodedImage {
    let len = (width as usize) * (height as usize) * 4;
    DecodedImage::from_rgba(width, height, vec![0u8; len])
}

#[test]
fn page_cache_enforces_byte_budget_and_protects_pinned_page() {
    let mut cache = PageCache::new(100_000);
    cache.insert(0, fake_image(100, 100), Some(0));
    cache.insert(1, fake_image(100, 100), Some(0));
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.current_bytes(), 80_000);

    cache.insert(2, fake_image(100, 100), Some(0));
    assert_eq!(cache.len(), 2);
    assert!(cache.current_bytes() <= cache.max_bytes());
    assert!(
        cache.contains(0),
        "pinned current page must survive eviction"
    );
    assert!(cache.contains(2));
    assert!(!cache.contains(1));

    cache.clear();
    assert!(cache.is_empty());
    assert_eq!(cache.current_bytes(), 0);
}

#[test]
fn thumb_cache_enforces_120_item_cap() {
    let mut cache = ThumbCache::new(ThumbCache::DEFAULT_CAPACITY);
    for id in 0..150_i64 {
        cache.insert(id, fake_image(10, 10));
    }
    assert_eq!(cache.len(), 120);
    assert!(cache.get(0).is_none());
    assert!(cache.get(149).is_some());
}

#[test]
fn thumb_cache_enforces_hard_byte_budget_for_hidpi_covers() {
    let mut cache = ThumbCache::with_limits(120, 400_000);
    for id in 0..10_i64 {
        cache.insert(id, fake_image(200, 200));
        assert!(cache.total_bytes() <= 400_000);
    }
    assert_eq!(cache.len(), 2);
    assert_eq!(cache.total_bytes(), 320_000);
    assert!(cache.get(0).is_none());
    assert!(cache.get(9).is_some());
}

#[test]
fn generation_counter_invalidates_stale_work() {
    let g = GenerationCounter::default();
    let t1 = g.current();
    assert_eq!(t1, 1);
    assert!(g.is_current(t1));
    let t2 = g.advance();
    assert!(!g.is_current(t1));
    assert!(g.is_current(t2));
}

#[test]
fn preload_plan_matches_n_plus_1_plus_2_minus_1() {
    assert_eq!(plan_preload_indices(0, 10), vec![0, 1, 2]);
    assert_eq!(plan_preload_indices(5, 10), vec![5, 6, 7, 4]);
    assert_eq!(plan_preload_indices(9, 10), vec![9, 8]);
    assert_eq!(plan_preload_indices(0, 1), vec![0]);

    assert_eq!(plan_preload_indices_with_ahead(3, 10, 1), vec![3, 4, 2]);
    assert_eq!(
        plan_preload_indices_with_ahead(3, 10, 4),
        vec![3, 4, 5, 6, 7, 2]
    );
}

#[test]
fn page_cache_invalidates_mismatched_render_keys_and_enforces_budget() {
    let mut cache = PageCache::new(100_000);
    let key_v1 = PageRenderKey {
        target_width: 100,
        target_height: 100,
        source_width: 200,
        source_height: 200,
        filter: ReaderResizeFilter::Lanczos3,
        upscale_small_pages: true,
        sharpen: ReaderSharpenLevel::Off,
        is_double_spread: false,
        config_hash: 111,
    };
    let key_v2 = PageRenderKey {
        filter: ReaderResizeFilter::Mitchell,
        sharpen: ReaderSharpenLevel::Light,
        config_hash: 222,
        ..key_v1
    };

    cache.insert_with_key(0, fake_image(100, 100), key_v1, Some(0));
    cache.insert_with_key(1, fake_image(100, 100), key_v1, Some(0));
    assert!(cache.contains_matching_key(0, &key_v1));
    assert!(!cache.contains_matching_key(0, &key_v2));
    assert!(cache.contains_matching_config(0, 111, Some(false)));
    assert!(!cache.contains_matching_config(0, 222, Some(false)));
    assert!(!cache.contains_matching_config(0, 111, Some(true)));
    assert!(cache.get_matching_key(0, &key_v2).is_none());

    cache.invalidate_mismatched_config(222, &[0]);
    assert!(cache.contains(0));
    assert!(!cache.contains(1));
    assert_eq!(cache.current_bytes(), 40_000);

    cache.insert_with_key(0, fake_image(100, 100), key_v2, Some(0));
    assert!(cache.contains_matching_key(0, &key_v2));
    assert_eq!(cache.current_bytes(), 40_000);
    assert!(cache.current_bytes() <= cache.max_bytes());

    cache.clear();
    assert_eq!(cache.current_bytes(), 0);
    assert!(cache.is_empty());
}
