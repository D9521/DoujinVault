//! Optional README showcase screenshot generator (`DV_README_SHOTS_DIR`),
//! rendering 100% SFW synthetic covers & manga pages using the real Slint UI.

use super::{render_window_frame, write_bmp_rgb};
use crate::{
    BookCardData, CandidateItem, CollectionItem, FontFamilyItem, GridRowData, MainWindow,
    SmartCollectionItem, TagChipData, Tokens, models, system_fonts, ui_helpers, workers,
};
use doujinvault_core::cache::DecodedImage;
use doujinvault_core::model::{Tag, TagNamespace};
use slint::ComponentHandle as _;
use slint::platform::software_renderer::MinimalSoftwareWindow;
use std::path::Path;
use std::rc::Rc;

/// Generate a crisp, graphic-design style SFW sample book cover poster.
fn make_art_cover(w: u32, h: u32, palette: ([u8; 3], [u8; 3], [u8; 3]), seed: u32) -> DecodedImage {
    let (c_top, c_bot, c_acc) = palette;
    let mut rgba = Vec::with_capacity((w * h * 4) as usize);
    let wf = w.max(1) as f32;
    let hf = h.max(1) as f32;

    for y in 0..h {
        let ty = y as f32 / hf;
        for x in 0..w {
            let tx = x as f32 / wf;
            let mut r = c_top[0] as f32 * (1.0 - ty) + c_bot[0] as f32 * ty;
            let mut g = c_top[1] as f32 * (1.0 - ty) + c_bot[1] as f32 * ty;
            let mut b = c_top[2] as f32 * (1.0 - ty) + c_bot[2] as f32 * ty;

            // Stylized sun / moon emblem
            let cx = 0.28 + ((seed % 5) as f32) * 0.11;
            let cy = 0.30 + ((seed % 3) as f32) * 0.08;
            let dx = (tx - cx) * wf / hf;
            let dy = ty - cy;
            let dist = (dx * dx + dy * dy).sqrt();
            if dist < 0.20 {
                let blend = if dist < 0.16 { 0.85 } else { 0.35 };
                r = r * (1.0 - blend) + c_acc[0] as f32 * blend;
                g = g * (1.0 - blend) + c_acc[1] as f32 * blend;
                b = b * (1.0 - blend) + c_acc[2] as f32 * blend;
            }

            // Diagonal graphic accent sash
            let band = (tx * 0.75 + ty * 0.55) - (0.68 + ((seed % 4) as f32) * 0.05);
            if band.abs() < 0.055 {
                r = r * 0.45 + c_acc[0] as f32 * 0.55;
                g = g * 0.45 + c_acc[1] as f32 * 0.55;
                b = b * 0.45 + c_acc[2] as f32 * 0.55;
            }

            // Crisp manga-book obi footer strip + subtle frame border
            if ty > 0.78 && ty < 0.90 {
                r = r * 0.25 + 18.0;
                g = g * 0.25 + 18.0;
                b = b * 0.25 + 24.0;
            }
            if x < 5 || x + 5 >= w || y < 5 || y + 5 >= h {
                r = r * 0.55 + 235.0 * 0.45;
                g = g * 0.55 + 235.0 * 0.45;
                b = b * 0.55 + 245.0 * 0.45;
            }

            rgba.push(r.clamp(0.0, 255.0) as u8);
            rgba.push(g.clamp(0.0, 255.0) as u8);
            rgba.push(b.clamp(0.0, 255.0) as u8);
            rgba.push(255);
        }
    }
    DecodedImage::from_rgba(w, h, rgba)
}

fn empty_card() -> BookCardData {
    BookCardData {
        valid: false,
        id: 0,
        title: slint::SharedString::new(),
        format_badge: slint::SharedString::new(),
        language_badge: slint::SharedString::new(),
        page_count: 0,
        last_read_page: 0,
        rating: 0,
        progress_ratio: 0.0,
        is_favorited: false,
        selected: false,
        cover: slint::Image::default(),
    }
}

fn make_chip(
    ns: &str,
    name: &str,
    label: &str,
    count: i32,
    bg: [u8; 3],
    fg: [u8; 3],
) -> TagChipData {
    TagChipData {
        valid: true,
        namespace: ns.into(),
        name: name.into(),
        label: label.into(),
        bg_color: slint::Color::from_rgb_u8(bg[0], bg[1], bg[2]),
        fg_color: slint::Color::from_rgb_u8(fg[0], fg[1], fg[2]),
        count,
    }
}

pub(super) fn export_readme_screenshots(
    ui: &MainWindow,
    sw: &Rc<MinimalSoftwareWindow>,
    out_dir: &Path,
) {
    let palettes: [([u8; 3], [u8; 3], [u8; 3]); 10] = [
        ([36, 52, 110], [18, 22, 48], [244, 114, 148]),
        ([125, 58, 92], [38, 24, 52], [250, 204, 132]),
        ([28, 86, 102], [18, 34, 48], [134, 228, 214]),
        ([78, 52, 128], [26, 22, 54], [212, 178, 255]),
        ([138, 72, 48], [46, 26, 28], [252, 218, 138]),
        ([34, 96, 72], [18, 40, 36], [164, 240, 178]),
        ([112, 44, 68], [32, 20, 36], [252, 164, 186]),
        ([46, 74, 124], [22, 30, 56], [156, 212, 252]),
        ([98, 74, 44], [36, 28, 22], [246, 206, 124]),
        ([54, 64, 96], [22, 26, 42], [234, 128, 164]),
    ];

    let specs: [(&str, &str, &str, i32, i32, i32, bool); 10] = [
        (
            "[星夜工房 (蒼井)] 放課後のスケッチブック [繁體中文]",
            "CBZ",
            "中",
            36,
            24,
            5,
            true,
        ),
        (
            "[桜色ノート (白石)] 春風と紅茶と図書室 [DL版]",
            "CBZ",
            "日",
            48,
            0,
            5,
            true,
        ),
        (
            "[月見茶房 (黒木)] 雨の日の喫茶店めぐり [中文翻譯]",
            "ZIP",
            "中",
            28,
            12,
            4,
            false,
        ),
        (
            "[青空アトリエ] 夏休みスケッチ集 Vol.2",
            "DIR",
            "日",
            64,
            64,
            5,
            true,
        ),
        (
            "[雪見堂 (花咲)] 冬コミイラスト総集編",
            "CBR",
            "日",
            52,
            0,
            4,
            false,
        ),
        (
            "[海風スタジオ] 夕暮れと自転車と坂道 [繁體中文]",
            "CBZ",
            "中",
            40,
            18,
            5,
            true,
        ),
        (
            "[猫耳書房 (森田)] 路地裏の黒猫日記",
            "CBZ",
            "日",
            32,
            0,
            4,
            false,
        ),
        (
            "[紅葉亭 (橘)] 秋色の商店街ウォーク [中文翻譯]",
            "EPUB",
            "中",
            44,
            44,
            4,
            false,
        ),
        (
            "[白銀舎] 星降る夜のキャンプ記録",
            "CBZ",
            "日",
            56,
            20,
            5,
            true,
        ),
        (
            "[朝日堂 (水瀬)] 週末ベーカリー図鑑 [繁體中文]",
            "CBZ",
            "中",
            30,
            0,
            4,
            false,
        ),
    ];

    let cards: Vec<BookCardData> = specs
        .iter()
        .enumerate()
        .map(|(i, (title, fmt, lang, pages, read_p, rating, fav))| {
            let cover_img = make_art_cover(240, 340, palettes[i], i as u32 + 1);
            BookCardData {
                valid: true,
                id: (i + 1) as i32,
                title: (*title).into(),
                format_badge: (*fmt).into(),
                language_badge: (*lang).into(),
                page_count: *pages,
                last_read_page: *read_p,
                rating: *rating,
                progress_ratio: if *pages > 0 {
                    (*read_p as f32 / *pages as f32).clamp(0.0, 1.0)
                } else {
                    0.0
                },
                is_favorited: *fav,
                selected: false,
                cover: models::decoded_to_slint_image(&cover_img),
            }
        })
        .collect();

    // 1. Library Home Screenshot (1280x780)
    let installed_fonts = system_fonts::enumerate_installed_fonts();
    let display_font = installed_fonts
        .iter()
        .find(|f| f.family.eq_ignore_ascii_case("Sarasa UI TC"))
        .or_else(|| {
            installed_fonts
                .iter()
                .find(|f| f.family.eq_ignore_ascii_case("Microsoft JhengHei"))
        })
        .map(|f| f.family.clone())
        .unwrap_or_else(|| "Microsoft JhengHei".to_string());
    {
        let tokens = ui.global::<Tokens>();
        tokens.set_font_family(display_font.clone().into());
        tokens.set_font_scale(1.0);
    }

    ui.set_show_settings(false);
    ui.set_show_duplicates(false);
    ui.set_active_view(0);
    ui.set_sidebar_open(true);
    ui.set_selection_mode(false);
    ui.set_selected_count(0);
    ui.set_total_books(128);
    ui.set_recent_books(14);
    ui.set_unmatched_books(5);
    ui.set_pending_unmatched_books(3);
    ui.set_not_found_books(2);
    ui.set_filtered_count(128);
    ui.set_grid_columns(5);
    ui.set_library_card_density(1);
    ui.set_library_cover_fit(0);
    ui.set_search_text(slint::SharedString::new());
    ui.set_filter_chips(slint::ModelRc::new(slint::VecModel::from(Vec::new())));
    ui.set_collections(slint::ModelRc::new(slint::VecModel::from(vec![
        CollectionItem {
            id: 1,
            name: "精選畫集".into(),
            count: 42,
            contains_book: true,
        },
        CollectionItem {
            id: 2,
            name: "治癒系日常".into(),
            count: 27,
            contains_book: false,
        },
        CollectionItem {
            id: 3,
            name: "待看清單".into(),
            count: 18,
            contains_book: false,
        },
    ])));
    ui.set_smart_collections(slint::ModelRc::new(slint::VecModel::from(vec![
        SmartCollectionItem {
            id: 1,
            name: "五星繁中未讀".into(),
            query_text: "language:chinese rating:>=5 status:unread".into(),
        },
        SmartCollectionItem {
            id: 2,
            name: "長篇作品".into(),
            query_text: "pages:>=40".into(),
        },
    ])));
    ui.set_popular_parodies(slint::ModelRc::new(slint::VecModel::from(vec![
        make_chip(
            "parody",
            "original",
            "原創",
            86,
            [50, 42, 77],
            [212, 200, 255],
        ),
        make_chip(
            "parody",
            "touhou",
            "東方",
            24,
            [50, 42, 77],
            [212, 200, 255],
        ),
    ])));
    ui.set_popular_artists(slint::ModelRc::new(slint::VecModel::from(vec![
        make_chip("artist", "aoi", "蒼井", 14, [74, 50, 32], [247, 195, 145]),
        make_chip(
            "artist",
            "shiraishi",
            "白石",
            11,
            [74, 50, 32],
            [247, 195, 145],
        ),
    ])));
    ui.set_popular_languages(slint::ModelRc::new(slint::VecModel::from(vec![
        make_chip(
            "language",
            "chinese",
            "中文",
            78,
            [30, 65, 48],
            [154, 230, 188],
        ),
        make_chip(
            "language",
            "japanese",
            "日文",
            50,
            [30, 65, 48],
            [154, 230, 188],
        ),
    ])));
    let rows = vec![
        GridRowData {
            row_index: 0,
            c0: cards[0].clone(),
            c1: cards[1].clone(),
            c2: cards[2].clone(),
            c3: cards[3].clone(),
            c4: cards[4].clone(),
            c5: empty_card(),
            c6: empty_card(),
        },
        GridRowData {
            row_index: 1,
            c0: cards[5].clone(),
            c1: cards[6].clone(),
            c2: cards[7].clone(),
            c3: cards[8].clone(),
            c4: cards[9].clone(),
            c5: empty_card(),
            c6: empty_card(),
        },
    ];
    ui.set_grid_rows(slint::ModelRc::new(slint::VecModel::from(rows)));
    let lib_frame = render_window_frame(sw, 1280, 780);
    write_bmp_rgb(&out_dir.join("library.bmp"), 1280, 780, &lib_frame);

    // 2. Detail View Screenshot (1280x780)
    let (dthumb_tx, _dthumb_rx) = crossbeam_channel::unbounded::<workers::DetailThumbRequest>();
    let detail_thumbs = models::DetailThumbRowModel::new(dthumb_tx);
    detail_thumbs.reset(12, 1);
    for p in 0..12usize {
        let thumb = make_art_cover(180, 250, palettes[p % palettes.len()], (p as u32) + 11);
        detail_thumbs.on_page_thumb_ready(1, p, thumb);
    }
    let sfw_tags = vec![
        Tag {
            id: 1,
            namespace: TagNamespace::Parody,
            name: "original".into(),
            name_zh: "原創".into(),
            book_count: 86,
        },
        Tag {
            id: 2,
            namespace: TagNamespace::Artist,
            name: "aoi".into(),
            name_zh: "蒼井".into(),
            book_count: 14,
        },
        Tag {
            id: 3,
            namespace: TagNamespace::Group,
            name: "hoshiyori_kobo".into(),
            name_zh: "星夜工房".into(),
            book_count: 9,
        },
        Tag {
            id: 4,
            namespace: TagNamespace::Category,
            name: "doujinshi".into(),
            name_zh: "同人誌".into(),
            book_count: 112,
        },
        Tag {
            id: 5,
            namespace: TagNamespace::Language,
            name: "chinese".into(),
            name_zh: "中文".into(),
            book_count: 78,
        },
        Tag {
            id: 6,
            namespace: TagNamespace::Language,
            name: "translated".into(),
            name_zh: "翻譯".into(),
            book_count: 64,
        },
        Tag {
            id: 7,
            namespace: TagNamespace::Female,
            name: "schoolgirl uniform".into(),
            name_zh: "水手服".into(),
            book_count: 35,
        },
        Tag {
            id: 8,
            namespace: TagNamespace::Mixed,
            name: "full color".into(),
            name_zh: "全彩".into(),
            book_count: 29,
        },
        Tag {
            id: 9,
            namespace: TagNamespace::Mixed,
            name: "sketchbook".into(),
            name_zh: "設定畫集".into(),
            book_count: 18,
        },
    ];
    ui.set_active_view(1);
    ui.set_detail_show_manual_editor(false);
    ui.set_detail_show_candidates(false);
    ui.set_detail_book_id(1);
    ui.set_detail_title("After-School Sketchbook".into());
    ui.set_detail_title_jp("[星夜工房 (蒼井)] 放課後のスケッチブック [繁體中文]".into());
    ui.set_detail_gallery_id("#518240".into());
    ui.set_detail_source_url("https://nhentai.net/g/518240/".into());
    ui.set_detail_raw_filename("[星夜工房 (蒼井)] 放課後のスケッチブック [繁體中文].cbz".into());
    ui.set_detail_page_count(36);
    ui.set_detail_last_read_page(24);
    ui.set_detail_rating(5);
    ui.set_detail_file_size("48.2 MB".into());
    ui.set_detail_format_badge("CBZ".into());
    ui.set_detail_imported_date("2026-12-30".into());
    ui.set_detail_has_content_tags(true);
    ui.set_detail_nh_not_found(false);
    ui.set_detail_has_offline_db(true);
    ui.set_detail_has_prev_book(true);
    ui.set_detail_has_next_book(true);
    ui.set_detail_cover(models::decoded_to_slint_image(&make_art_cover(
        300,
        420,
        palettes[0],
        1,
    )));
    ui.set_detail_tag_groups(slint::ModelRc::new(slint::VecModel::from(
        ui_helpers::build_grouped_tags(&sfw_tags),
    )));
    ui.set_detail_thumb_rows(slint::ModelRc::from(detail_thumbs));
    let detail_frame = render_window_frame(sw, 1280, 780);
    write_bmp_rgb(&out_dir.join("detail.bmp"), 1280, 780, &detail_frame);

    // 2b. Expandable Candidate Picker Modal Screenshot (1280x780, 100% SFW)
    ui.set_detail_show_candidates(true);
    ui.set_detail_candidates_expanded(false);
    ui.set_detail_candidate_source_label("離線庫 · E-Hentai".into());
    ui.set_detail_candidate_search_query("放課後のスケッチブック".into());
    ui.set_detail_candidates(slint::ModelRc::new(slint::VecModel::from(vec![
        CandidateItem {
            index: 0,
            source_name: "離線 E-Hentai".into(),
            confidence: 99,
            language_badge: "中文".into(),
            visual_verified: true,
            tags_hydrated: true,
            title: "[Hoshiyori Kobo (Aoi)] After-School Sketchbook [Chinese]".into(),
            title_jp: "[星夜工房 (蒼井)] 放課後のスケッチブック [繁體中文]".into(),
            page_count: 36,
            source_url: "https://e-hentai.org/g/2984120/a7c91f4e20/".into(),
            tag_preview: "原創 · 蒼井 · 星夜工房 · 水手服 · 全彩 · 設定畫集".into(),
        },
        CandidateItem {
            index: 1,
            source_name: "離線 E-Hentai".into(),
            confidence: 91,
            language_badge: "日文".into(),
            visual_verified: true,
            tags_hydrated: false,
            title: "[Hoshiyori Kobo (Aoi)] After-School Sketchbook [Digital]".into(),
            title_jp: "[星夜工房 (蒼井)] 放課後のスケッチブック [DL版]".into(),
            page_count: 36,
            source_url: "https://e-hentai.org/g/2971042/8e4b2c1a90/".into(),
            tag_preview: "點選即可秒讀完整標籤並套用中文翻譯字典".into(),
        },
        CandidateItem {
            index: 2,
            source_name: "離線 E-Hentai".into(),
            confidence: 78,
            language_badge: "日文".into(),
            visual_verified: false,
            tags_hydrated: false,
            title: "[Hoshiyori Kobo (Aoi)] After-School Sketchbook Vol.2".into(),
            title_jp: "[星夜工房 (蒼井)] 放課後のスケッチブック 2".into(),
            page_count: 42,
            source_url: "https://e-hentai.org/g/3045198/5d2a7e1f33/".into(),
            tag_preview: "點選即可秒讀完整標籤並套用中文翻譯字典".into(),
        },
        CandidateItem {
            index: 3,
            source_name: "離線 E-Hentai".into(),
            confidence: 72,
            language_badge: "英文".into(),
            visual_verified: false,
            tags_hydrated: false,
            title: "[Hoshiyori Kobo (Aoi)] After-School Sketchbook [English]".into(),
            title_jp: "[星夜工房 (蒼井)] 放課後のスケッチブック [英譯]".into(),
            page_count: 36,
            source_url: "https://e-hentai.org/g/2990112/1b9f4e2a65/".into(),
            tag_preview: "點選即可秒讀完整標籤並套用中文翻譯字典".into(),
        },
        CandidateItem {
            index: 4,
            source_name: "離線 E-Hentai".into(),
            confidence: 65,
            language_badge: "日文".into(),
            visual_verified: false,
            tags_hydrated: false,
            title: "[Hoshiyori Kobo] Sketchbook Illustration Collection".into(),
            title_jp: "[星夜工房] スケッチブック総集編".into(),
            page_count: 68,
            source_url: "https://e-hentai.org/g/3102488/9f3c6a0e12/".into(),
            tag_preview: "點選即可秒讀完整標籤並套用中文翻譯字典".into(),
        },
    ])));
    let candidates_frame = render_window_frame(sw, 1280, 780);
    write_bmp_rgb(
        &out_dir.join("candidates.bmp"),
        1280,
        780,
        &candidates_frame,
    );
    ui.set_detail_show_candidates(false);

    // 3. Reader View Screenshot (1280x780, Double-Page Manga Spread + Thumbnail Drawer)
    let left_art = make_art_cover(460, 680, palettes[1], 2);
    let right_art = make_art_cover(460, 680, palettes[0], 1);
    ui.set_active_view(2);
    ui.set_reader_book_title("[星夜工房 (蒼井)] 放課後のスケッチブック [繁體中文]".into());
    ui.set_reader_format_badge("CBZ".into());
    ui.set_reader_view_mode(2);
    ui.set_reader_dpi_scale(1.0);
    ui.set_reader_total_pages(36);
    ui.set_reader_current_page(5);
    ui.set_reader_double_primary_w(440.0);
    ui.set_reader_double_primary_h(650.0);
    ui.set_reader_double_secondary_w(440.0);
    ui.set_reader_double_secondary_h(650.0);
    ui.set_reader_show_secondary(true);
    ui.set_reader_show_corner_page(true);
    ui.set_reader_show_drawer(true);
    ui.set_reader_show_context_menu(false);
    ui.set_reader_bookmarks(slint::ModelRc::new(slint::VecModel::from(vec![
        crate::BookmarkItem {
            page_index: 5,
            page_label: "第 6 頁".into(),
            note: "彩頁插畫".into(),
        },
        crate::BookmarkItem {
            page_index: 17,
            page_label: "第 18 頁".into(),
            note: "重點分鏡".into(),
        },
    ])));
    ui.set_reader_primary_image(models::decoded_to_slint_image(&right_art));
    ui.set_reader_secondary_image(models::decoded_to_slint_image(&left_art));
    let reader_frame = render_window_frame(sw, 1280, 780);
    write_bmp_rgb(&out_dir.join("reader.bmp"), 1280, 780, &reader_frame);
    ui.set_reader_show_drawer(false);

    // 4. Settings -> Appearance Font Picker Screenshot (1280x780, filtered "更紗 ui" with selected highlight)
    ui.set_active_view(0);
    ui.set_show_settings(true);
    ui.set_settings_active_tab(1);
    ui.set_settings_ui_font_family(display_font.into());
    ui.set_settings_ui_font_scale(1);
    ui.set_settings_renderer_backend(0);
    ui.set_settings_total_font_count(installed_fonts.len() as i32);
    let filtered: Vec<FontFamilyItem> =
        system_fonts::filter_installed_fonts(&installed_fonts, "更紗 ui")
            .into_iter()
            .map(|f| FontFamilyItem {
                family: f.family.clone().into(),
                localized_name: f.localized_name.clone().into(),
            })
            .collect();
    if !filtered.is_empty() {
        ui.set_settings_font_search_query("更紗 ui".into());
        ui.set_settings_font_list(slint::ModelRc::new(slint::VecModel::from(filtered)));
    }
    let _ = render_window_frame(sw, 1280, 780);
    sw.dispatch_event(slint::platform::WindowEvent::PointerScrolled {
        position: slint::LogicalPosition::new(760.0, 360.0),
        delta_x: 0.0,
        delta_y: -250.0,
    });
    let settings_frame = render_window_frame(sw, 1280, 780);
    write_bmp_rgb(
        &out_dir.join("settings_fonts.bmp"),
        1280,
        780,
        &settings_frame,
    );

    // 5. Settings -> Metadata & Offline DB Fuzzy Engine Screenshot (1280x780)
    ui.set_settings_active_tab(3);
    ui.set_settings_offline_db(r"D:\Archive\E-Hentai\api_dump.sqlite".into());
    ui.set_settings_meta_health_offline("離線庫可用（2,564,325 筆）".into());
    ui.set_settings_meta_health_offline_ok(true);
    ui.set_settings_offline_index_ready(true);
    ui.set_settings_offline_index_status("已就緒 · 2,564,325 筆（本地 FTS5 模糊索引）".into());
    ui.set_settings_is_building_offline_index(false);
    ui.set_settings_is_offline_matching(false);
    ui.set_settings_offline_task_status(
        "離線批量秒配完成：命中 176 本（封面 SHA-1 124 / 標題 50 / 模糊 2）".into(),
    );
    let _ = render_window_frame(sw, 1280, 780);
    sw.dispatch_event(slint::platform::WindowEvent::PointerScrolled {
        position: slint::LogicalPosition::new(760.0, 360.0),
        delta_x: 0.0,
        delta_y: -480.0,
    });
    let offline_frame = render_window_frame(sw, 1280, 780);
    write_bmp_rgb(
        &out_dir.join("settings_offline.bmp"),
        1280,
        780,
        &offline_frame,
    );
    ui.set_show_settings(false);
}
