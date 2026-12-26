use super::*;
use crate::model::EdgeSensitivity;

fn tall_page() -> ViewportMetrics {
    ViewportMetrics::new(1500.0, 1000.0)
}

fn fit_page() -> ViewportMetrics {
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

    let _ = nav.on_wheel(1.0, m, 1000);
    assert_eq!(nav.scroll_y(), 500.0);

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

    let a1 = nav.on_wheel(-1.0, m, 2000);
    assert_eq!(
        a1,
        NavAction::ScrollTo {
            scroll_y: 0.0,
            feedback: EdgeFeedback::TopHint
        }
    );

    let a2 = nav.on_wheel(-0.3, m, 2050);
    assert_eq!(
        a2,
        NavAction::NoOp {
            feedback: EdgeFeedback::TopHint
        }
    );

    let a3 = nav.on_wheel(-0.5, m, 2160);
    assert_eq!(
        a3,
        NavAction::PrevPage {
            anchor: ScrollAnchor::Bottom
        }
    );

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
    assert_eq!(
        nav.on_wheel(1.0, m, 1050),
        NavAction::NoOp {
            feedback: EdgeFeedback::None
        }
    );
    assert_eq!(
        nav.on_wheel(-1.0, m, 1080),
        NavAction::PrevPage {
            anchor: ScrollAnchor::Top
        }
    );
}

#[test]
fn nan_wheel_delta_is_safely_ignored() {
    let mut nav = ReaderNavigator::new(EdgeSensitivity::Standard);
    assert_eq!(
        nav.on_wheel(f32::NAN, fit_page(), 1000),
        NavAction::NoOp {
            feedback: EdgeFeedback::None
        }
    );
    assert_eq!(
        nav.on_wheel(f32::INFINITY, tall_page(), 1000),
        NavAction::NoOp {
            feedback: EdgeFeedback::None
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

    assert_eq!(
        nav.on_wheel(1.0, m, 1000),
        NavAction::ScrollTo {
            scroll_y: 500.0,
            feedback: EdgeFeedback::None
        }
    );
    assert_eq!(
        nav.on_wheel(2.0, m, 2000),
        NavAction::NoOp {
            feedback: EdgeFeedback::None
        }
    );
    assert_eq!(
        nav.on_wheel(1.0, fit_page(), 3000),
        NavAction::NoOp {
            feedback: EdgeFeedback::None
        }
    );
}

#[test]
fn double_page_single_cover_keeps_cover_solo_and_pairs_following_pages() {
    assert!(!should_show_double_spread(0, 10, false, true));
    assert!(should_show_double_spread(1, 10, false, true));
    assert!(!should_show_double_spread(1, 10, true, true));
    assert_eq!(compute_double_page_target(0, 10, false, true, true), 1);
    assert_eq!(compute_double_page_target(1, 10, false, true, true), 3);
    assert_eq!(compute_double_page_target(1, 10, false, true, false), 0);
    assert_eq!(compute_double_page_target(3, 10, false, true, false), 1);

    assert!(should_show_double_spread(0, 10, false, false));
    assert_eq!(compute_double_page_target(0, 10, false, false, true), 2);
    assert_eq!(compute_double_page_target(2, 10, false, false, false), 0);
}

#[test]
fn strip_row_height_matches_slint_formula_across_widths_and_dpi() {
    assert_eq!(compute_strip_row_height(1360.0, 1.0, 1.42), 1562.0);
    assert_eq!(compute_strip_row_height(1920.0, 1.0, 1.42), 1562.0);
    assert_eq!(compute_strip_row_height(800.0, 1.0, 1.42), 1136.0);
    assert!((compute_strip_row_height(1360.0, 1.25, 1.42) - 1562.4).abs() < 1e-4);
    assert!((compute_strip_row_height(800.0, 1.5, 1.41) - 1128.0).abs() < 1e-4);
    assert!((compute_strip_row_height(801.0, 2.0, 1.42) - 1137.5).abs() < 1e-4);
    assert_eq!(compute_strip_row_height(800.0, 1.0, 0.3), 400.0);
    assert_eq!(compute_strip_row_height(1360.0, 1.0, 0.0), 1562.0);
    assert_eq!(compute_strip_row_height(1360.0, 1.0, f32::NAN), 1562.0);
}

#[test]
fn strip_page_offset_y_accumulates_mixed_aspects_and_defaults() {
    assert_eq!(compute_strip_page_offset_y(0, &[], 1360.0, 1.0), 0.0);
    assert_eq!(compute_strip_page_offset_y(10, &[], 1360.0, 1.0), 15620.0);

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
        assert_eq!(
            compute_strip_page_at_scroll_y(-50.0, vp_h, &ratios, vp_w, dpi),
            0
        );
        assert_eq!(
            compute_strip_page_at_scroll_y(0.0, vp_h, &ratios, vp_w, dpi),
            0
        );
        let total = compute_strip_total_height(&ratios, vp_w, dpi);
        assert_eq!(
            compute_strip_page_at_scroll_y(total + 500.0, vp_h, &ratios, vp_w, dpi),
            ratios.len() - 1
        );
    }
    assert_eq!(
        compute_strip_page_at_scroll_y(500.0, 860.0, &[], 1360.0, 1.0),
        0
    );
}

#[test]
fn listview_scroll_y_maps_accurately_with_heterogeneous_offscreen_pages() {
    let mut ratios = vec![1.42_f32; 20];
    ratios[4] = 0.70;
    ratios[9] = 0.70;

    let lv_content_h = 20.0 * 1562.0;
    let lv_scroll_y = 10.0 * 1562.0;
    let mapped =
        map_listview_scroll_y_to_cumulative(lv_scroll_y, lv_content_h, &ratios, 1360.0, 1.0);
    assert_eq!(
        compute_strip_page_at_scroll_y(mapped, 860.0, &ratios, 1360.0, 1.0),
        10
    );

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
    assert_eq!(
        compute_detail_thumb_visible_rows(0.0, 800.0, 620.0, 0),
        None
    );
    assert_eq!(
        compute_detail_thumb_visible_rows(0.0, 800.0, 900.0, 50),
        Some((0, 3))
    );
    assert_eq!(
        compute_detail_thumb_visible_rows(0.0, 800.0, 560.0, 50),
        Some((0, 4))
    );
    assert_eq!(
        compute_detail_thumb_visible_rows(3000.0, 800.0, 560.0, 50),
        Some((9, 17))
    );
    assert_eq!(
        compute_detail_thumb_visible_rows(2000.0, 800.0, 560.0, 5),
        Some((4, 4))
    );
}
