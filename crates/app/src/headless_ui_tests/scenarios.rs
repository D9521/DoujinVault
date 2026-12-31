//! Individual headless Slint visual and interaction verification scenarios.

use super::{
    build_synthetic_manga_page, export_zoomed_comparison_sheet, make_solid_page,
    render_window_frame, write_bmp_rgb,
};
use crate::{FontFamilyItem, MainWindow, Tokens, models, system_fonts, ui_helpers, workers};
use doujinvault_core::archive::PagePayload;
use doujinvault_core::cache::{
    PageCache, compute_prescale_width, compute_reader_page_layout, decode_and_prescale,
    render_page_from_raw,
};
use doujinvault_core::model::{
    ReaderResizeFilter, ReaderSharpenLevel, Tag, TagInput, TagNamespace, ViewMode,
};
use slint::ComponentHandle as _;
use slint::Model as _;
use slint::platform::software_renderer::MinimalSoftwareWindow;
use std::path::Path;
use std::rc::Rc;

fn demo_editor_tags() -> Vec<TagInput> {
    let specs: [(TagNamespace, &str, Option<&str>); 11] = [
        (TagNamespace::Artist, "goma gorilla", None),
        (TagNamespace::Group, "kurogoma seizou koujou", None),
        (TagNamespace::Female, "big breasts", Some("巨乳")),
        (TagNamespace::Female, "sole female", Some("單女")),
        (TagNamespace::Female, "business suit", Some("西裝")),
        (TagNamespace::Female, "stockings", Some("絲襪")),
        (TagNamespace::Mixed, "bondage", Some("捆綁")),
        (TagNamespace::Mixed, "uncensored", Some("無修正")),
        (TagNamespace::Language, "chinese", Some("中文")),
        (TagNamespace::Language, "translated", Some("翻譯")),
        (TagNamespace::Category, "doujinshi", Some("同人誌")),
    ];
    specs
        .into_iter()
        .map(|(namespace, name, zh)| TagInput {
            namespace,
            name: name.to_string(),
            name_zh: zh.map(ToString::to_string),
        })
        .collect()
}

pub(super) fn verify_settings_and_editor(
    ui: &MainWindow,
    sw: &Rc<MinimalSoftwareWindow>,
    out_dir: Option<&Path>,
) -> Vec<TagInput> {
    ui.set_show_settings(true);
    ui.set_settings_active_tab(0);
    ui.set_settings_data_dir_path(r"D:\DoujinVaultData".into());
    ui.set_settings_data_dir_source_text(
        "目前模式：使用者自訂目錄（自訂路徑儲存於系統使用者目錄，透過 Scoop 更新程式不會遺失資料）"
            .into(),
    );
    ui.set_settings_data_dir_can_change(true);
    ui.set_settings_data_dir_has_custom(true);
    ui.set_settings_data_dir_show_confirm(true);
    ui.set_settings_data_dir_pending_target(r"E:\VaultBackup".into());
    ui.set_settings_data_dir_target_has_db(false);
    ui.set_settings_data_dir_is_migrating(false);
    let settings_tab0_min = render_window_frame(sw, 960, 620);
    assert!(
        settings_tab0_min
            .iter()
            .any(|p| p.r > 20 || p.g > 20 || p.b > 20)
    );
    ui.set_settings_data_dir_show_confirm(false);

    ui.set_settings_active_tab(1);
    let installed_fonts = system_fonts::enumerate_installed_fonts();
    assert!(
        !installed_fonts.is_empty(),
        "system font enumeration must return installed fonts"
    );
    let font_items: Vec<FontFamilyItem> = installed_fonts
        .iter()
        .map(|f| FontFamilyItem {
            family: f.family.clone().into(),
            localized_name: f.localized_name.clone().into(),
        })
        .collect();
    ui.set_settings_total_font_count(font_items.len() as i32);
    ui.set_settings_font_list(slint::ModelRc::new(slint::VecModel::from(font_items)));
    ui.set_settings_font_search_query(slint::SharedString::new());
    ui.set_settings_ui_font_family("Microsoft JhengHei".into());
    ui.set_settings_ui_font_scale(1);
    let settings_tab1_jhenghei = render_window_frame(sw, 1360, 860);
    let settings_tab1_min = render_window_frame(sw, 960, 620);
    assert!(
        settings_tab1_min
            .iter()
            .any(|p| p.r > 20 || p.g > 20 || p.b > 20)
    );

    // Verify real font switching at IDENTICAL scale visibly alters rendered glyphs
    // (proving Slint 1.19 actually loads the selected font rather than silently falling back).
    let sarasa_font = installed_fonts
        .iter()
        .find(|f| f.family.to_ascii_lowercase().contains("sarasa ui tc"))
        .or_else(|| {
            installed_fonts
                .iter()
                .find(|f| f.family.to_ascii_lowercase().contains("sarasa"))
        })
        .map(|f| f.family.clone());
    let maple_font = installed_fonts
        .iter()
        .find(|f| f.family.to_ascii_lowercase().contains("maple"))
        .map(|f| f.family.clone());

    let alt_font = sarasa_font
        .clone()
        .or_else(|| maple_font.clone())
        .or_else(|| {
            installed_fonts
                .iter()
                .find(|f| f.family.eq_ignore_ascii_case("Microsoft YaHei"))
                .map(|f| f.family.clone())
        })
        .or_else(|| {
            installed_fonts
                .iter()
                .find(|f| !f.family.eq_ignore_ascii_case("Microsoft JhengHei"))
                .map(|f| f.family.clone())
        })
        .unwrap_or_else(|| "Microsoft YaHei".to_string());

    // Keep font scale identical (1 = 100%) and change ONLY font-family on Tokens + preview
    {
        let tokens = ui.global::<Tokens>();
        tokens.set_font_family(alt_font.clone().into());
    }
    ui.set_settings_ui_font_family(alt_font.clone().into());
    let settings_tab1_alt_same_scale = render_window_frame(sw, 1360, 860);
    assert_ne!(
        settings_tab1_jhenghei, settings_tab1_alt_same_scale,
        "switching font family alone (Microsoft JhengHei -> {alt_font}) must visibly change rendered glyphs"
    );

    if let Some(ref maple) = maple_font
        && maple != &alt_font
    {
        let tokens = ui.global::<Tokens>();
        tokens.set_font_family(maple.clone().into());
        ui.set_settings_ui_font_family(maple.clone().into());
        let settings_tab1_maple = render_window_frame(sw, 1360, 860);
        assert_ne!(
            settings_tab1_alt_same_scale, settings_tab1_maple,
            "switching font family ({alt_font} -> {maple}) must visibly change rendered glyphs"
        );
    }

    // Filter list to `sarasa` and scroll down slightly to also snapshot the preview card
    {
        let tokens = ui.global::<Tokens>();
        tokens.set_font_family(alt_font.clone().into());
    }
    ui.set_settings_ui_font_family(alt_font.into());
    ui.set_settings_ui_font_scale(1);
    let settings_tab1_alt_std = render_window_frame(sw, 1360, 860);
    let settings_tab1_alt_min = render_window_frame(sw, 960, 620);

    // Scroll Tab 1 down to inspect the font picker + scale/renderer + live preview card
    let _ = render_window_frame(sw, 1360, 860);
    sw.dispatch_event(slint::platform::WindowEvent::PointerScrolled {
        position: slint::LogicalPosition::new(760.0, 420.0),
        delta_x: 0.0,
        delta_y: -360.0,
    });
    let settings_tab1_scrolled_std = render_window_frame(sw, 1360, 860);

    let _ = render_window_frame(sw, 960, 620);
    sw.dispatch_event(slint::platform::WindowEvent::PointerScrolled {
        position: slint::LogicalPosition::new(560.0, 320.0),
        delta_x: 0.0,
        delta_y: -360.0,
    });
    let settings_tab1_scrolled_min = render_window_frame(sw, 960, 620);

    // Also test searching "sarasa" and verifying filtered list + selected row visual highlight
    let sarasa_filtered: Vec<FontFamilyItem> =
        system_fonts::filter_installed_fonts(&installed_fonts, "更紗")
            .into_iter()
            .map(|f| FontFamilyItem {
                family: f.family.clone().into(),
                localized_name: f.localized_name.clone().into(),
            })
            .collect();
    if !sarasa_filtered.is_empty() {
        ui.set_settings_font_search_query("更紗".into());
        ui.set_settings_font_list(slint::ModelRc::new(slint::VecModel::from(sarasa_filtered)));
    }
    let settings_tab1_filtered_std = render_window_frame(sw, 1360, 860);

    if let Some(dir) = out_dir {
        write_bmp_rgb(
            &dir.join("settings_tab1_jhenghei_1360x860.bmp"),
            1360,
            860,
            &settings_tab1_jhenghei,
        );
        write_bmp_rgb(
            &dir.join("settings_tab1_alt_1360x860.bmp"),
            1360,
            860,
            &settings_tab1_alt_std,
        );
        write_bmp_rgb(
            &dir.join("settings_tab1_alt_960x620.bmp"),
            960,
            620,
            &settings_tab1_alt_min,
        );
        write_bmp_rgb(
            &dir.join("settings_tab1_scrolled_1360x860.bmp"),
            1360,
            860,
            &settings_tab1_scrolled_std,
        );
        write_bmp_rgb(
            &dir.join("settings_tab1_scrolled_960x620.bmp"),
            960,
            620,
            &settings_tab1_scrolled_min,
        );
        write_bmp_rgb(
            &dir.join("settings_tab1_filtered_sarasa_1360x860.bmp"),
            1360,
            860,
            &settings_tab1_filtered_std,
        );
    }
    {
        let tokens = ui.global::<Tokens>();
        tokens.set_font_family("Microsoft JhengHei".into());
    }

    ui.set_settings_active_tab(2);
    ui.set_settings_reader_resize_filter(0);
    ui.set_settings_reader_upscale_small_pages(true);
    ui.set_settings_reader_sharpen(1);
    ui.set_settings_renderer_backend(0);

    let settings_std = render_window_frame(sw, 1360, 860);
    let settings_min = render_window_frame(sw, 960, 620);
    assert!(
        settings_std
            .iter()
            .any(|p| p.r > 20 || p.g > 20 || p.b > 20)
    );
    assert!(
        settings_min
            .iter()
            .any(|p| p.r > 20 || p.g > 20 || p.b > 20)
    );
    if let Some(dir) = out_dir {
        write_bmp_rgb(
            &dir.join("settings_tab2_1360x860.bmp"),
            1360,
            860,
            &settings_std,
        );
        write_bmp_rgb(
            &dir.join("settings_tab2_960x620.bmp"),
            960,
            620,
            &settings_min,
        );
    }

    ui.set_show_settings(false);
    ui.set_active_view(1);
    ui.set_detail_title("Fukujuu OL".into());
    ui.set_detail_manual_title("Fukujuu OL".into());
    ui.set_detail_manual_title_jp("[黒ゴマ製造工場 (ゴマゴリラ)] 服従OL".into());
    ui.set_detail_manual_source_url("https://nhentai.net/g/512345/".into());
    ui.set_detail_manual_lang_badge_index(0);
    ui.set_detail_manual_selected_ns_index(4);
    ui.set_detail_manual_tag_input(slint::SharedString::new());
    ui.set_detail_manual_batch_mode(false);

    let demo_tags = demo_editor_tags();
    let demo_sugs = vec![
        Tag {
            id: 1,
            namespace: TagNamespace::Female,
            name: "glasses".to_string(),
            name_zh: "眼鏡".to_string(),
            book_count: 120,
        },
        Tag {
            id: 2,
            namespace: TagNamespace::Female,
            name: "pantyhose".to_string(),
            name_zh: "連褲襪".to_string(),
            book_count: 95,
        },
        Tag {
            id: 3,
            namespace: TagNamespace::Female,
            name: "office lady".to_string(),
            name_zh: "OL".to_string(),
            book_count: 88,
        },
        Tag {
            id: 4,
            namespace: TagNamespace::Female,
            name: "ponytail".to_string(),
            name_zh: "馬尾".to_string(),
            book_count: 74,
        },
    ];
    ui.set_detail_manual_tag_count(demo_tags.len() as i32);
    ui.set_detail_manual_editor_tag_groups(slint::ModelRc::new(slint::VecModel::from(
        ui_helpers::build_editor_tag_groups(&demo_tags),
    )));
    ui.set_detail_manual_suggestion_rows(slint::ModelRc::new(slint::VecModel::from(
        ui_helpers::build_editor_suggestion_rows(&demo_sugs, TagNamespace::Female),
    )));
    ui.set_detail_show_manual_editor(true);

    let editor_std = render_window_frame(sw, 1360, 860);
    let editor_min = render_window_frame(sw, 960, 620);
    assert!(editor_std.iter().any(|p| p.r > 20 || p.g > 20 || p.b > 20));
    assert!(editor_min.iter().any(|p| p.r > 20 || p.g > 20 || p.b > 20));
    if let Some(dir) = out_dir {
        write_bmp_rgb(
            &dir.join("metadata_editor_1360x860.bmp"),
            1360,
            860,
            &editor_std,
        );
        write_bmp_rgb(
            &dir.join("metadata_editor_960x620.bmp"),
            960,
            620,
            &editor_min,
        );
    }
    ui.set_detail_show_manual_editor(false);
    demo_tags
}

pub(super) fn verify_reader_1to1_resampling(
    ui: &MainWindow,
    sw: &Rc<MinimalSoftwareWindow>,
    out_dir: Option<&Path>,
) {
    ui.set_show_settings(false);
    ui.set_active_view(2);
    ui.set_reader_view_mode(1);
    ui.set_reader_dpi_scale(1.0);
    ui.set_reader_show_secondary(false);

    let raw_manga = build_synthetic_manga_page(1600, 2240);
    let layout = compute_reader_page_layout(
        1600,
        2240,
        1360.0,
        860.0,
        1.0,
        ViewMode::FitHeight,
        1.0,
        false,
    );
    let (cw, ch) = layout.snapped_logical_size(1.0);
    ui.set_reader_content_w(cw);
    ui.set_reader_content_h(ch);

    let old_w = compute_prescale_width(1360, 1.0, 1.0);
    let old_img = decode_and_prescale(
        PagePayload::Rgba {
            width: raw_manga.width,
            height: raw_manga.height,
            pixels: raw_manga.rgba.to_vec(),
        },
        old_w,
    )
    .unwrap();
    ui.set_reader_primary_image(models::decoded_to_slint_image(&old_img));
    let frame_old = render_window_frame(sw, 1360, 860);

    let render_variant = |filter, sharpen| {
        render_page_from_raw(
            &raw_manga,
            layout.target_phys_w,
            layout.target_phys_h,
            filter,
            true,
            sharpen,
            64 * 1024 * 1024,
        )
        .unwrap()
    };

    let new_lanczos = render_variant(ReaderResizeFilter::Lanczos3, ReaderSharpenLevel::Off);
    assert_eq!((new_lanczos.width, new_lanczos.height), (614, 860));
    ui.set_reader_primary_image(models::decoded_to_slint_image(&new_lanczos));
    let frame_lanczos = render_window_frame(sw, 1360, 860);

    let new_mitchell = render_variant(ReaderResizeFilter::Mitchell, ReaderSharpenLevel::Off);
    ui.set_reader_primary_image(models::decoded_to_slint_image(&new_mitchell));
    let frame_mitchell = render_window_frame(sw, 1360, 860);

    let new_sharp = render_variant(ReaderResizeFilter::Lanczos3, ReaderSharpenLevel::Light);
    ui.set_reader_primary_image(models::decoded_to_slint_image(&new_sharp));
    let frame_sharp = render_window_frame(sw, 1360, 860);

    let count_aa_grays = |frame: &[slint::Rgb8Pixel]| -> usize {
        (0..860usize)
            .flat_map(|y| (373..987usize).map(move |x| frame[y * 1360 + x].r))
            .filter(|v| (35..=225).contains(v))
            .count()
    };
    let aa_old = count_aa_grays(&frame_old);
    let aa_new = count_aa_grays(&frame_lanczos);
    assert!(
        aa_new > aa_old,
        "1:1 Lanczos3 should retain richer anti-aliased gray transitions (new={aa_new}, old={aa_old})"
    );

    if let Some(dir) = out_dir {
        export_zoomed_comparison_sheet(
            &dir.join("reader_compare_old_lanczos_mitchell_sharp_3x.bmp"),
            &[&frame_old, &frame_lanczos, &frame_mitchell, &frame_sharp],
            1360,
            (373 + 220, 260, 240, 300),
            3,
        );
        export_zoomed_comparison_sheet(
            &dir.join("screentone_compare_old_lanczos_mitchell_3x.bmp"),
            &[&frame_old, &frame_lanczos, &frame_mitchell],
            1360,
            (373 + 50, 140, 220, 260),
            3,
        );
    }
}

pub(super) fn verify_vertical_strip_jump(ui: &MainWindow, sw: &Rc<MinimalSoftwareWindow>) {
    let strip_cache = std::sync::Arc::new(std::sync::Mutex::new(PageCache::new(256 * 1024 * 1024)));
    {
        let mut cache = strip_cache.lock().unwrap();
        for p in 0..20usize {
            let img = match p {
                0 => make_solid_page(1100, 1562, 230, 40, 40),
                4 => make_solid_page(1100, 770, 30, 70, 180),
                10 => make_solid_page(1100, 1562, 30, 220, 70),
                1..=9 => make_solid_page(1100, 1562, 30, 50, 140),
                _ => make_solid_page(1100, 1562, 120, 40, 160),
            };
            cache.insert(p, img, None);
        }
    }

    let strip_model = models::StripPageModel::new(std::sync::Arc::clone(&strip_cache));
    ui.set_reader_strip_pages(slint::ModelRc::from(strip_model.clone()));
    ui.set_show_settings(false);
    ui.set_active_view(2);
    ui.set_reader_view_mode(3);
    ui.set_reader_dpi_scale(1.0);
    ui.set_reader_total_pages(20);
    ui.set_reader_current_page(10);

    strip_model.set_jump_focus(Some(10));
    strip_model.set_active(true);
    strip_model.set_page_count(20);

    let target_y_p11 = strip_model.page_offset_y(10, 1360.0, 1.0);
    assert!(target_y_p11 > 10_000.0);

    ui.invoke_scroll_reader_strip_to_page(10);
    let _first_pass = render_window_frame(sw, 1360, 860);
    ui.invoke_scroll_reader_strip_to_page(10);
    strip_model.set_jump_focus(None);
    let frame_p11 = render_window_frame(sw, 1360, 860);

    let actual_y = ui.invoke_get_reader_strip_scroll_y();
    let actual_content_h = ui.invoke_get_reader_strip_content_height();
    assert!(actual_y > 10_000.0);
    assert_eq!(ui.get_reader_current_page(), 10);
    let center_p11 = frame_p11[430 * 1360 + 680];
    assert!(center_p11.g > 180 && center_p11.r < 80 && center_p11.b < 110);
    assert_eq!(
        strip_model.page_at_listview_scroll(actual_y, actual_content_h, 860.0, 1360.0, 1.0),
        10
    );

    strip_cache
        .lock()
        .unwrap()
        .insert(9, make_solid_page(1100, 770, 40, 80, 200), None);
    assert!(strip_model.notify_page_ready(9));
    let adjusted_y_p11 = strip_model.page_offset_y(10, 1360.0, 1.0);
    assert!((target_y_p11 - adjusted_y_p11 - 792.0).abs() <= 1.0);

    ui.invoke_scroll_reader_strip_to_page(10);
    let frame_reanchored = render_window_frame(sw, 1360, 860);
    let center_re = frame_reanchored[430 * 1360 + 680];
    assert!(center_re.g > 180 && center_re.r < 80 && center_re.b < 110);
    assert_eq!(
        strip_model.page_at_listview_scroll(
            ui.invoke_get_reader_strip_scroll_y(),
            ui.invoke_get_reader_strip_content_height(),
            860.0,
            1360.0,
            1.0,
        ),
        10
    );

    ui.invoke_scroll_reader_strip_to_page(0);
    let frame_p1 = render_window_frame(sw, 1360, 860);
    let center_p1 = frame_p1[430 * 1360 + 680];
    assert!(center_p1.r > 180 && center_p1.g < 80 && center_p1.b < 80);
    assert_eq!(
        strip_model.page_at_listview_scroll(
            ui.invoke_get_reader_strip_scroll_y(),
            ui.invoke_get_reader_strip_content_height(),
            860.0,
            1360.0,
            1.0,
        ),
        0
    );

    let empty_cache = std::sync::Arc::new(std::sync::Mutex::new(PageCache::new(16 * 1024 * 1024)));
    let gated_model = models::StripPageModel::new(empty_cache);
    let requested = Rc::new(std::cell::RefCell::new(Vec::<usize>::new()));
    let req_log = Rc::clone(&requested);
    gated_model.set_requester(move |p| req_log.borrow_mut().push(p));
    gated_model.set_jump_focus(Some(10));
    gated_model.set_page_count(20);
    let _ = gated_model.row_data(0);
    let _ = gated_model.row_data(10);
    assert_eq!(*requested.borrow(), vec![10]);
    gated_model.set_jump_focus(None);
    let _ = gated_model.row_data(0);
    assert_eq!(*requested.borrow(), vec![10, 0]);
}

pub(super) fn verify_unified_detail_scroll(
    ui: &MainWindow,
    sw: &Rc<MinimalSoftwareWindow>,
    demo_tags: &[TagInput],
    out_dir: Option<&Path>,
) {
    let (dthumb_tx, dthumb_rx) = crossbeam_channel::unbounded::<workers::DetailThumbRequest>();
    let detail_thumbs = models::DetailThumbRowModel::new(dthumb_tx);
    detail_thumbs.reset(48, 7);
    for p in 0..48usize {
        let color = if p < 24 {
            (35, 190, 95)
        } else {
            (235, 165, 35)
        };
        detail_thumbs.on_page_thumb_ready(
            7,
            p,
            make_solid_page(180, 240, color.0, color.1, color.2),
        );
    }

    let scroll_events = Rc::new(std::cell::RefCell::new(Vec::<(f32, f32, f32)>::new()));
    let log = Rc::clone(&scroll_events);
    let model_ref = Rc::clone(&detail_thumbs);
    ui.on_detail_scrolled(move |sy, vh, gy| {
        log.borrow_mut().push((sy, vh, gy));
        model_ref.update_visible_window(sy, vh, gy);
    });

    ui.set_show_settings(false);
    ui.set_detail_show_manual_editor(false);
    ui.set_active_view(1);
    ui.set_detail_book_id(42);
    ui.set_detail_title("Shiriana Benjo da".into());
    ui.set_detail_title_jp("[黒ゴマ製造工場 (ゴマゴリラ)] 尻穴便女 堕 [中国翻訳] [無修正]".into());
    ui.set_detail_gallery_id("#539311".into());
    ui.set_detail_source_url("https://nhentai.net/g/539311/".into());
    ui.set_detail_page_count(48);
    ui.set_detail_file_size("42.8 MB".into());
    ui.set_detail_format_badge("CBZ".into());
    ui.set_detail_imported_date("2026-12-19".into());
    ui.set_detail_has_content_tags(false);
    ui.set_detail_nh_not_found(true);
    ui.set_detail_has_offline_db(true);
    let detail_offline_960 = render_window_frame(sw, 960, 620);
    assert!(
        detail_offline_960
            .iter()
            .any(|p| p.r > 40 || p.g > 40 || p.b > 40)
    );
    if let Some(dir) = out_dir {
        write_bmp_rgb(
            &dir.join("detail_offline_banner_960x620.bmp"),
            960,
            620,
            &detail_offline_960,
        );
    }
    ui.set_detail_has_content_tags(true);
    ui.set_detail_nh_not_found(false);
    ui.set_detail_cover(models::decoded_to_slint_image(&make_solid_page(
        248, 330, 180, 95, 110,
    )));
    ui.set_detail_tag_groups(slint::ModelRc::new(slint::VecModel::from(
        ui_helpers::build_grouped_tags(
            &demo_tags
                .iter()
                .enumerate()
                .map(|(i, t)| Tag {
                    id: (i + 1) as i64,
                    namespace: t.namespace,
                    name: t.name.clone(),
                    name_zh: t.name_zh.clone().unwrap_or_default(),
                    book_count: 100 + i as i64,
                })
                .collect::<Vec<_>>(),
        ),
    )));
    ui.set_detail_thumb_rows(slint::ModelRc::from(detail_thumbs.clone()));

    let detail_top_1360 = render_window_frame(sw, 1360, 860);
    let detail_top_960 = render_window_frame(sw, 960, 620);
    let detail_top = render_window_frame(sw, 1360, 860);

    sw.dispatch_event(slint::platform::WindowEvent::PointerScrolled {
        position: slint::LogicalPosition::new(680.0, 260.0),
        delta_x: 0.0,
        delta_y: -520.0,
    });
    let detail_scrolled = render_window_frame(sw, 1360, 860);
    assert!(detail_scrolled != detail_top);

    let last_scroll_y = scroll_events
        .borrow()
        .last()
        .map(|(sy, _, _)| *sy)
        .unwrap_or(0.0);
    assert!(last_scroll_y > 300.0);
    let green_px = detail_scrolled
        .iter()
        .skip(120 * 1360)
        .take(500 * 1360)
        .filter(|p| p.g > 160 && p.r < 70 && p.b < 130)
        .count();
    assert!(green_px > 50_000);

    while dthumb_rx.try_recv().is_ok() {}
    detail_thumbs.reset(300, 99);
    for r in 0..50usize {
        let _ = detail_thumbs.row_data(r);
    }
    let mut requested_initial = Vec::new();
    while let Ok(req) = dthumb_rx.try_recv() {
        if let workers::DetailThumbRequest::DecodePage { page_index, .. } = req {
            requested_initial.push(page_index);
        }
    }
    assert!(!requested_initial.is_empty() && requested_initial.len() <= 24);

    detail_thumbs.update_visible_window(3000.0, 800.0, 560.0);
    let mut requested_deep = Vec::new();
    while let Ok(req) = dthumb_rx.try_recv() {
        if let workers::DetailThumbRequest::DecodePage { page_index, .. } = req {
            requested_deep.push(page_index);
        }
    }
    assert!(requested_deep.iter().any(|&p| p >= 60));

    if let Some(dir) = out_dir {
        write_bmp_rgb(
            &dir.join("detail_unified_top_1360x860.bmp"),
            1360,
            860,
            &detail_top_1360,
        );
        write_bmp_rgb(
            &dir.join("detail_unified_top_960x620.bmp"),
            960,
            620,
            &detail_top_960,
        );
        write_bmp_rgb(
            &dir.join("detail_unified_scrolled_1360x860.bmp"),
            1360,
            860,
            &detail_scrolled,
        );
    }
}

pub(super) fn verify_v1_1_ux_views(
    ui: &MainWindow,
    sw: &Rc<MinimalSoftwareWindow>,
    out_dir: Option<&Path>,
) {
    // 1. Library onboarding + FilterChips + BatchBar at 1360x860 & 960x620
    ui.set_show_settings(false);
    ui.set_show_duplicates(false);
    ui.set_active_view(0);
    ui.set_total_books(0);
    ui.set_filtered_count(0);
    ui.set_filter_chips(slint::ModelRc::new(slint::VecModel::from(vec![
        crate::FilterChipItem {
            token_index: 0,
            raw_token: "status:unread".into(),
            label: "狀態:未讀".into(),
            negated: false,
        },
        crate::FilterChipItem {
            token_index: 1,
            raw_token: "-male:yaoi".into(),
            label: "排除 男性:yaoi".into(),
            negated: true,
        },
    ])));
    ui.set_selection_mode(true);
    ui.set_selected_count(3);
    let lib_min = render_window_frame(sw, 960, 620);
    assert!(lib_min.iter().any(|p| p.r > 40 || p.g > 40 || p.b > 40));
    ui.set_selection_mode(false);
    ui.set_selected_count(0);

    // 2. Reader with Bookmark Drawer & End-of-Book Prompt at 960x620
    ui.set_active_view(2);
    ui.set_reader_view_mode(2);
    ui.set_reader_double_offset(1);
    ui.set_reader_show_drawer(true);
    ui.set_reader_end_of_book_prompt("已到最後一頁 — 再按一次翻頁切換下一本".into());
    ui.set_reader_bookmarks(slint::ModelRc::new(slint::VecModel::from(vec![
        crate::BookmarkItem {
            page_index: 4,
            page_label: "第 5 頁".into(),
            note: slint::SharedString::new(),
        },
    ])));
    let reader_min = render_window_frame(sw, 960, 620);
    assert!(reader_min.iter().any(|p| p.r > 40 || p.g > 40 || p.b > 40));
    ui.set_reader_show_drawer(false);
    ui.set_reader_end_of_book_prompt(slint::SharedString::new());

    // 3. Duplicates Dialog & Settings Metadata Readiness Card + Offline Index Controls at 960x620
    ui.set_active_view(0);
    ui.set_show_settings(true);
    ui.set_settings_active_tab(3);
    ui.set_settings_meta_health_api("nhentai API Key 已填入".into());
    ui.set_settings_meta_health_api_ok(true);
    ui.set_settings_meta_health_dict("中文標籤字典已就緒（已載入 24,500 筆詞條）".into());
    ui.set_settings_meta_health_dict_ok(true);
    ui.set_settings_meta_health_offline(
        r"離線元資料庫已就緒：E:\api_dump.sqlite（模糊索引已就緒 · 2564325 筆）".into(),
    );
    ui.set_settings_meta_health_offline_ok(true);
    ui.set_settings_offline_db(r"E:\api_dump.sqlite".into());
    ui.set_settings_offline_index_ready(true);
    ui.set_settings_offline_index_status(
        "模糊索引已就緒：已索引 2564325 筆畫廊（本地索引 210 MB，單本離線搜尋 < 50ms）".into(),
    );
    ui.set_settings_offline_task_status(
        "離線秒配完成：掃描 425 本未匹配，補齊 280 本（SHA-1: 190 / 標題: 60 / 模糊: 30），耗時 3.2 秒"
            .into(),
    );
    let settings_meta = render_window_frame(sw, 960, 620);
    assert!(
        settings_meta
            .iter()
            .any(|p| p.r > 40 || p.g > 40 || p.b > 40)
    );
    if let Some(dir) = out_dir {
        write_bmp_rgb(
            &dir.join("settings_tab3_offline_960x620.bmp"),
            960,
            620,
            &settings_meta,
        );
    }

    ui.set_show_settings(false);
    ui.set_show_duplicates(true);
    ui.set_duplicate_total_books(2);
    ui.set_duplicate_groups(slint::ModelRc::new(slint::VecModel::from(vec![
        crate::DuplicateGroupItem {
            reason_label: "完全相同封面（SHA-1: abcdef1234… · 2 本）".into(),
            books: slint::ModelRc::new(slint::VecModel::from(vec![
                crate::DuplicateBookItem {
                    id: 1,
                    title: "Sample A".into(),
                    format_badge: "CBZ".into(),
                    page_count: 24,
                    file_path: "D:\\books\\sample_a.cbz".into(),
                },
                crate::DuplicateBookItem {
                    id: 2,
                    title: "Sample A Copy".into(),
                    format_badge: "DIR".into(),
                    page_count: 24,
                    file_path: "D:\\books\\sample_a_dir".into(),
                },
            ])),
        },
    ])));
    let dups_min = render_window_frame(sw, 960, 620);
    assert!(dups_min.iter().any(|p| p.r > 40 || p.g > 40 || p.b > 40));
    ui.set_show_duplicates(false);

    // 4. P2 (#16/#17/#18): Smart Collections + Search History + Reader Context Menu + Remote Settings
    ui.set_active_view(0);
    ui.set_smart_collections(slint::ModelRc::new(slint::VecModel::from(vec![
        crate::SmartCollectionItem {
            id: 1,
            name: "高分中文未讀".into(),
            query_text: "language:chinese rating:>=4 status:unread".into(),
        },
    ])));
    ui.set_search_history(slint::ModelRc::new(slint::VecModel::from(vec![
        crate::SearchHistoryItem {
            query: "artist:goma_gorilla".into(),
            use_count: 3,
        },
        crate::SearchHistoryItem {
            query: "status:unread rating:>=4".into(),
            use_count: 1,
        },
    ])));
    ui.set_show_search_history(true);
    let hist_min = render_window_frame(sw, 960, 620);
    assert!(hist_min.iter().any(|p| p.r > 40 || p.g > 40 || p.b > 40));
    ui.set_show_search_history(false);

    ui.set_active_view(2);
    ui.set_reader_slideshow_active(true);
    ui.set_reader_slideshow_secs(5);
    ui.set_reader_show_context_menu(true);
    let ctx_min = render_window_frame(sw, 960, 620);
    assert!(ctx_min.iter().any(|p| p.r > 40 || p.g > 40 || p.b > 40));
    ui.set_reader_show_context_menu(false);
    ui.set_reader_slideshow_active(false);

    ui.set_active_view(0);
    ui.set_show_settings(true);
    ui.set_settings_active_tab(4);
    ui.set_settings_lan_server_running(true);
    ui.set_settings_lan_server_web_url("http://192.168.1.50:8787/".into());
    ui.set_settings_lan_server_opds_url("http://192.168.1.50:8787/opds".into());
    ui.set_settings_lan_server_status_text("已在通訊埠 8787 監聽 — 區域網路".into());
    let remote_min = render_window_frame(sw, 960, 620);
    assert!(remote_min.iter().any(|p| p.r > 40 || p.g > 40 || p.b > 40));
    ui.set_show_settings(false);

    // 5. Element-specific right-click context menus across Library, Detail, and Taxonomy views
    ui.set_active_view(0);
    let _ = render_window_frame(sw, 1360, 860);
    // Dispatch actual right-click inside the Library top-bar search input box to verify TextInput right-click propagation
    let search_pos = slint::LogicalPosition::new(360.0, 29.0);
    sw.dispatch_event(slint::platform::WindowEvent::PointerPressed {
        position: search_pos,
        button: slint::platform::PointerEventButton::Right,
    });
    sw.dispatch_event(slint::platform::WindowEvent::PointerReleased {
        position: search_pos,
        button: slint::platform::PointerEventButton::Right,
    });
    let _ = render_window_frame(sw, 1360, 860);
    assert_eq!(
        ui.get_library_el_ctx_kind(),
        6,
        "right-clicking the search input must open search context menu (kind=6)"
    );
    ui.set_library_el_ctx_kind(0);

    for kind in [1, 2, 3, 4, 5, 6] {
        ui.set_library_el_ctx_kind(kind);
        let frame = render_window_frame(sw, 960, 620);
        assert!(frame.iter().any(|p| p.r > 40 || p.g > 40 || p.b > 40));
    }
    ui.set_library_el_ctx_kind(0);

    ui.set_active_view(1);
    for kind in [1, 2, 3, 4, 5, 6, 7, 8] {
        ui.set_detail_ctx_kind(kind);
        let frame = render_window_frame(sw, 960, 620);
        assert!(frame.iter().any(|p| p.r > 40 || p.g > 40 || p.b > 40));
    }
    ui.set_detail_ctx_kind(0);

    ui.set_active_view(3);
    ui.set_taxonomy_ctx_visible(true);
    let tax_ctx = render_window_frame(sw, 960, 620);
    assert!(tax_ctx.iter().any(|p| p.r > 40 || p.g > 40 || p.b > 40));
    ui.set_taxonomy_ctx_visible(false);
}

pub(super) fn verify_candidate_picker_modal(
    ui: &MainWindow,
    sw: &Rc<MinimalSoftwareWindow>,
    out_dir: Option<&Path>,
) {
    ui.set_show_settings(false);
    ui.set_show_duplicates(false);
    ui.set_detail_show_manual_editor(false);
    ui.set_active_view(1);
    ui.set_detail_title("彼女催眠 1".into());
    ui.set_detail_candidate_search_query("彼女催眠 1".into());
    ui.set_detail_candidate_source_label("nhentai".into());
    ui.set_detail_is_fetching(false);

    let sample_candidates = vec![
        crate::CandidateItem {
            index: 0,
            source_name: "nhentai".into(),
            confidence: 100,
            language_badge: "中".into(),
            visual_verified: true,
            tags_hydrated: true,
            title: "[Ranshi to Kimi to. (santa)] Kanojo Saimin [Chinese] [Digital]".into(),
            title_jp: "[乱視と君と。 (santa)] 彼女催眠 [中国翻訳] [DL版]".into(),
            page_count: 48,
            source_url: "https://nhentai.net/g/519736/".into(),
            tag_preview:
                "artist:santa, group:ranshi to kimi to., language:chinese, female:mind control"
                    .into(),
        },
        crate::CandidateItem {
            index: 1,
            source_name: "nhentai".into(),
            confidence: 94,
            language_badge: "日".into(),
            visual_verified: true,
            tags_hydrated: true,
            title: "[Ranshi to Kimi to. (santa)] Kanojo Saimin [Digital]".into(),
            title_jp: "[乱視と君と。 (santa)] 彼女催眠 [DL版]".into(),
            page_count: 48,
            source_url: "https://nhentai.net/g/519700/".into(),
            tag_preview: "artist:santa, group:ranshi to kimi to., language:japanese".into(),
        },
        crate::CandidateItem {
            index: 2,
            source_name: "nhentai".into(),
            confidence: 88,
            language_badge: "英".into(),
            visual_verified: false,
            tags_hydrated: true,
            title: "[Ranshi to Kimi to. (santa)] Kanojo Saimin [English]".into(),
            title_jp: String::new().into(),
            page_count: 48,
            source_url: "https://nhentai.net/g/519712/".into(),
            tag_preview: "artist:santa, language:english, language:translated".into(),
        },
        crate::CandidateItem {
            index: 3,
            source_name: "nhentai".into(),
            confidence: 38,
            language_badge: "中".into(),
            visual_verified: false,
            tags_hydrated: false,
            title: "[Ranshi to Kimi to. (santa)] Kanojo Saimin 2 [Chinese]".into(),
            title_jp: "[乱視と君と。 (santa)] 彼女催眠 2 [中国翻訳]".into(),
            page_count: 46,
            source_url: "https://nhentai.net/g/560001/".into(),
            tag_preview: String::new().into(),
        },
        crate::CandidateItem {
            index: 4,
            source_name: "nhentai".into(),
            confidence: 38,
            language_badge: "中".into(),
            visual_verified: false,
            tags_hydrated: false,
            title: "[Ranshi to Kimi to. (santa)] Kanojo Saimin 3 [Chinese]".into(),
            title_jp: "[乱視と君と。 (santa)] 彼女催眠 3 [中国翻訳]".into(),
            page_count: 50,
            source_url: "https://nhentai.net/g/610002/".into(),
            tag_preview: String::new().into(),
        },
        crate::CandidateItem {
            index: 5,
            source_name: "nhentai".into(),
            confidence: 38,
            language_badge: "中".into(),
            visual_verified: false,
            tags_hydrated: false,
            title: "[Ranshi to Kimi to. (santa)] Kanojo Saimin 4 [Chinese] [Digital]".into(),
            title_jp: "[乱視と君と。 (santa)] 彼女催眠 4 [中国翻訳] [DL版]".into(),
            page_count: 48,
            source_url: "https://nhentai.net/g/679121/".into(),
            tag_preview: String::new().into(),
        },
    ];

    ui.set_detail_candidates(slint::ModelRc::new(slint::VecModel::from(
        sample_candidates,
    )));
    ui.set_detail_candidates_expanded(false);
    ui.set_detail_show_candidates(true);

    let collapsed_1360 = render_window_frame(sw, 1360, 860);
    let collapsed_960 = render_window_frame(sw, 960, 620);
    assert!(
        collapsed_1360
            .iter()
            .any(|p| p.r > 40 || p.g > 40 || p.b > 40)
    );
    assert!(
        collapsed_960
            .iter()
            .any(|p| p.r > 40 || p.g > 40 || p.b > 40)
    );

    // Toggle expand-all and verify rendered modal visibly updates (header, footer button, list)
    ui.set_detail_candidates_expanded(true);
    let expanded_1360 = render_window_frame(sw, 1360, 860);
    let expanded_960 = render_window_frame(sw, 960, 620);
    assert_ne!(
        collapsed_1360, expanded_1360,
        "expanding candidate picker at 1360x860 must visibly update rendered frame"
    );
    assert_ne!(
        collapsed_960, expanded_960,
        "expanding candidate picker at 960x620 must visibly update rendered frame"
    );

    if let Some(dir) = out_dir {
        write_bmp_rgb(
            &dir.join("candidate_picker_collapsed_1360x860.bmp"),
            1360,
            860,
            &collapsed_1360,
        );
        write_bmp_rgb(
            &dir.join("candidate_picker_expanded_1360x860.bmp"),
            1360,
            860,
            &expanded_1360,
        );
        write_bmp_rgb(
            &dir.join("candidate_picker_collapsed_960x620.bmp"),
            960,
            620,
            &collapsed_960,
        );
        write_bmp_rgb(
            &dir.join("candidate_picker_expanded_960x620.bmp"),
            960,
            620,
            &expanded_960,
        );
    }

    ui.set_detail_candidates_expanded(false);
    ui.set_detail_show_candidates(false);
}
