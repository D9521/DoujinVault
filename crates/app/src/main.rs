#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod audit_bench;
mod controller;
mod models;
mod ui_helpers;
mod win_platform;
mod workers;

slint::include_modules!();

use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::time::{SystemTime, UNIX_EPOCH};

fn install_crash_log_hook(data_dir: &Path) {
    let primary_log = data_dir.join("crash.log");
    let default_hook = std::panic::take_hook();

    std::panic::set_hook(Box::new(move |info| {
        let ts = SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map(|d| d.as_secs())
            .unwrap_or(0);
        let thread_name = std::thread::current()
            .name()
            .unwrap_or("unnamed")
            .to_string();
        let location = info
            .location()
            .map(|l| format!("{}:{}:{}", l.file(), l.line(), l.column()))
            .unwrap_or_else(|| "<unknown>".to_string());
        let payload = if let Some(s) = info.payload().downcast_ref::<&str>() {
            (*s).to_string()
        } else if let Some(s) = info.payload().downcast_ref::<String>() {
            s.clone()
        } else {
            "<non-string panic payload>".to_string()
        };
        let backtrace = std::backtrace::Backtrace::force_capture();

        let entry = format!(
            "=== DoujinVault Panic (unix={ts}) ===\nthread: {thread_name}\nlocation: {location}\nmessage: {payload}\nbacktrace:\n{backtrace}\n\n"
        );

        let write_to = |path: &Path| -> std::io::Result<()> {
            if let Some(parent) = path.parent() {
                std::fs::create_dir_all(parent)?;
            }
            let mut file = std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(path)?;
            file.write_all(entry.as_bytes())?;
            file.flush()
        };

        if write_to(&primary_log).is_err() {
            let _ = write_to(&PathBuf::from("data").join("crash.log"));
        }

        default_hook(info);
    }));
}

fn run_headless_batch_match(
    limit: usize,
    retry_not_found: bool,
    out_path: Option<&Path>,
) -> anyhow::Result<()> {
    let data_dir = doujinvault_core::scanner::resolve_data_dir();
    let db_path = data_dir.join("doujinvault.sqlite");
    let log_path = data_dir.join("batch_match.log");
    let mut db = doujinvault_core::db::Database::open(&db_path)?;
    let settings = db.load_settings()?;
    let dict = if !settings.eh_translation_path.trim().is_empty() {
        doujinvault_core::metadata::eh_translation::load_eh_translation_file(&PathBuf::from(
            &settings.eh_translation_path,
        ))
        .ok()
    } else {
        None
    };

    let cfg =
        doujinvault_core::metadata::online_fetcher::OnlineFetchConfig::from_settings_with_interval(
            &settings.nhentai_api_key,
            settings.proxy_mode,
            &settings.proxy_url,
            settings.batch_interval_preset,
        );
    let mut targets = if retry_not_found {
        db.list_nh_not_found_books()?
    } else {
        db.list_unmatched_books()?
    };
    if limit > 0 && targets.len() > limit {
        targets.truncate(limit);
    }

    let aliases = db.learn_artist_aliases().unwrap_or_default();
    let provider =
        doujinvault_core::metadata::batch_matcher::LiveMetadataProvider::with_aliases(&cfg, aliases);
    let run_opts = doujinvault_core::metadata::batch_matcher::BatchRunOptions {
        auto_fallback_ehentai: settings.auto_fallback_ehentai,
    };
    let summary = doujinvault_core::metadata::batch_matcher::run_online_batch_match_with_options(
        &mut db,
        &targets,
        doujinvault_core::metadata::batch_matcher::BatchMode::SmartMultiSource,
        run_opts,
        &provider,
        dict.as_ref(),
        None,
        Some(&log_path),
        |_| {},
    );

    let report = format!(
        "data_dir={}\nprocessed={}/{}\nmatched_total={}\nmatched_nhentai={}\nmatched_ehentai={}\nnot_found={}\nnet_failed={}\nnh_disabled_reason={:?}\nlast_error={:?}\nstop_error={:?}\nsummary={}\n",
        data_dir.display(),
        summary.processed,
        summary.total,
        summary.matched_total(),
        summary.matched_nhentai,
        summary.matched_ehentai,
        summary.not_found,
        summary.net_failed,
        summary.nh_disabled_reason,
        summary.last_error,
        summary.stop_error,
        summary.format_summary_line(
            doujinvault_core::metadata::batch_matcher::BatchMode::SmartMultiSource
        ),
    );
    if let Some(p) = out_path {
        std::fs::write(p, &report)?;
    } else {
        print!("{report}");
    }
    Ok(())
}

fn main() -> anyhow::Result<()> {
    // Support headless Release quantitative benchmark & memory audit mode
    let args: Vec<String> = std::env::args().collect();
    if args.iter().any(|a| a == "--audit-bench") {
        let out_path = args
            .windows(2)
            .find(|w| w[0] == "--audit-out")
            .map(|w| std::path::PathBuf::from(&w[1]));
        return audit_bench::run_audit_benchmark(out_path.as_deref());
    }
    if let Some(limit_str) = args
        .windows(2)
        .find(|w| w[0] == "--batch-match-limit")
        .map(|w| &w[1])
    {
        let limit = limit_str.parse::<usize>().unwrap_or(20);
        let retry_not_found = args.iter().any(|a| a == "--retry-not-found");
        let out_path = args
            .windows(2)
            .find(|w| w[0] == "--batch-out")
            .map(|w| std::path::PathBuf::from(&w[1]));
        return run_headless_batch_match(limit, retry_not_found, out_path.as_deref());
    }

    let data_dir = doujinvault_core::scanner::resolve_data_dir();
    install_crash_log_hook(&data_dir);

    // Resolve Slint renderer backend from SQLite `app_settings` before creating the window,
    // defaulting to dirty-region software renderer (`winit-software`) unless overridden via
    // environment variable `SLINT_BACKEND` or user Settings (`RendererBackend::Gpu`).
    if std::env::var_os("SLINT_BACKEND").is_none() {
        let db_path = data_dir.join("doujinvault.sqlite");
        let configured_backend = if db_path.is_file() {
            doujinvault_core::db::Database::open(&db_path)
                .ok()
                .and_then(|db| db.load_kv_setting("renderer_backend").ok().flatten())
                .map(|raw| doujinvault_core::model::RendererBackend::from_str_db(&raw))
                .unwrap_or_default()
        } else {
            doujinvault_core::model::RendererBackend::Software
        };
        // SAFETY: Called once at process startup before any threads are spawned.
        unsafe {
            std::env::set_var("SLINT_BACKEND", configured_backend.slint_backend_env());
        }
    }

    let window = MainWindow::new()?;
    controller::init_and_bind(&window, data_dir)?;
    window.run()?;
    Ok(())
}

#[cfg(test)]
mod headless_ui_tests {
    use super::*;
    use doujinvault_core::archive::PagePayload;
    use doujinvault_core::cache::{
        DecodedImage, compute_prescale_width, compute_reader_page_layout, decode_and_prescale,
        render_page_from_raw,
    };
    use doujinvault_core::model::{ReaderResizeFilter, ReaderSharpenLevel, ViewMode};
    use slint::platform::software_renderer::{MinimalSoftwareWindow, RepaintBufferType};
    use slint::platform::{Platform, WindowAdapter};
    use slint::{PhysicalSize, Rgb8Pixel};
    use std::rc::Rc;

    struct HeadlessPlatform {
        window: Rc<MinimalSoftwareWindow>,
    }

    impl Platform for HeadlessPlatform {
        fn create_window_adapter(&self) -> Result<Rc<dyn WindowAdapter>, slint::PlatformError> {
            Ok(self.window.clone())
        }
    }

    fn write_bmp_rgb(path: &Path, width: u32, height: u32, pixels: &[Rgb8Pixel]) {
        let row_stride = (width as usize * 3).div_ceil(4) * 4;
        let pixel_bytes = row_stride * (height as usize);
        let file_size = 54 + pixel_bytes;
        let mut out = Vec::with_capacity(file_size);
        // BITMAPFILEHEADER
        out.extend_from_slice(b"BM");
        out.extend_from_slice(&(file_size as u32).to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&54u32.to_le_bytes());
        // BITMAPINFOHEADER
        out.extend_from_slice(&40u32.to_le_bytes());
        out.extend_from_slice(&(width as i32).to_le_bytes());
        out.extend_from_slice(&(-(height as i32)).to_le_bytes()); // top-down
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

    /// Generate a 1600x2240 high-contrast monochrome manga test page with:
    /// - Thin diagonal speech-bubble outlines (aliasing stress test)
    /// - CJK-style multi-stroke glyph blocks (readability test)
    /// - Dense 2x2 / 3x3 halftone screentone regions (moiré stress test)
    fn build_synthetic_manga_page(w: u32, h: u32) -> DecodedImage {
        let mut rgba = vec![248u8; (w * h * 4) as usize];
        let mut set_px = |x: i32, y: i32, val: u8| {
            if x >= 0 && y >= 0 && (x as u32) < w && (y as u32) < h {
                let idx = (((y as u32) * w + (x as u32)) * 4) as usize;
                rgba[idx] = val;
                rgba[idx + 1] = val;
                rgba[idx + 2] = val;
                rgba[idx + 3] = 255;
            }
        };

        // 1. Halftone screentone background in left/bottom panel (high-density dots)
        for y in 120..1100 {
            for x in 100..780 {
                let dot = ((x % 4 == 0 && y % 4 == 0) || (x % 4 == 2 && y % 4 == 2))
                    || (y > 600 && (x + y) % 3 == 0);
                if dot {
                    set_px(x, y, 42);
                }
            }
        }

        // 2. Manga panel outer frame + thin diagonal speed lines
        for y in 80..2160 {
            for dx in 0..4 {
                set_px(80 + dx, y, 16);
                set_px(w as i32 - 80 - dx, y, 16);
            }
        }
        for x in 80..(w as i32 - 80) {
            for dy in 0..4 {
                set_px(x, 80 + dy, 16);
                set_px(x, 2160 - dy, 16);
            }
        }
        // Thin diagonal lines (2px wide) at shallow angles where software nearest-neighbor breaks lines
        for k in 0..14 {
            let y0 = 140 + k * 55;
            for x in 820..1500 {
                let fy = (y0 as f32) + ((x - 820) as f32) * 0.27;
                let iy = fy.round() as i32;
                set_px(x, iy, 18);
                set_px(x, iy + 1, 18);
            }
        }

        // 3. Elliptical speech bubble with diagonal tail and crisp thin outline
        let cx = 1140.0_f32;
        let cy = 1420.0_f32;
        let rx = 310.0_f32;
        let ry = 420.0_f32;
        for y in 950..1900 {
            for x in 780..1500 {
                let dx = (x as f32 - cx) / rx;
                let dy = (y as f32 - cy) / ry;
                let r = (dx * dx + dy * dy).sqrt();
                if r < 1.0 {
                    set_px(x, y, 255);
                }
                if (r - 1.0).abs() < 0.0085 {
                    set_px(x, y, 12);
                }
            }
        }

        // 4. Vertical manga dialogue glyph strokes inside speech bubble (sharp CJK-like strokes)
        for col in 0..4 {
            let gx = 980 + col * 95;
            for row in 0..5 {
                let gy = 1140 + row * 108;
                // Outer box + inner cross + diagonal stroke (simulating dense kanji/hanzi)
                for t in 0..64 {
                    for s in 0..3 {
                        set_px(gx + t, gy + s, 14);
                        set_px(gx + t, gy + 64 - s, 14);
                        set_px(gx + s, gy + t, 14);
                        set_px(gx + 64 - s, gy + t, 14);
                        set_px(gx + t, gy + 31 + s, 14);
                        set_px(gx + 31 + s, gy + t, 14);
                        // Diagonal stroke
                        set_px(gx + t, gy + (t * 3 / 4) + s, 14);
                    }
                }
            }
        }

        DecodedImage::from_rgba(w, h, rgba)
    }

    fn render_window_frame(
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

    #[test]
    fn headless_settings_tab2_and_reader_1to1_visual_verification() {
        let sw = MinimalSoftwareWindow::new(RepaintBufferType::NewBuffer);
        slint::platform::set_platform(Box::new(HeadlessPlatform {
            window: sw.clone(),
        }))
        .expect("install headless software platform");

        let ui = MainWindow::new().expect("instantiate MainWindow");
        let out_dir = std::env::var_os("DV_VISUAL_OUT_DIR").map(PathBuf::from);
        if let Some(ref dir) = out_dir {
            std::fs::create_dir_all(dir).expect("create visual output dir");
        }

        // ── 1. Settings Tab 2 (閱讀器體驗) Layout Verification at 1360x860 & 960x620 ──
        ui.set_show_settings(true);
        ui.set_settings_active_tab(2);
        ui.set_settings_reader_resize_filter(0);
        ui.set_settings_reader_upscale_small_pages(true);
        ui.set_settings_reader_sharpen(1);
        ui.set_settings_renderer_backend(0);

        let settings_std = render_window_frame(&sw, 1360, 860);
        let settings_min = render_window_frame(&sw, 960, 620);
        assert!(settings_std.iter().any(|p| p.r > 20 || p.g > 20 || p.b > 20));
        assert!(settings_min.iter().any(|p| p.r > 20 || p.g > 20 || p.b > 20));
        if let Some(ref dir) = out_dir {
            write_bmp_rgb(&dir.join("settings_tab2_1360x860.bmp"), 1360, 860, &settings_std);
            write_bmp_rgb(&dir.join("settings_tab2_960x620.bmp"), 960, 620, &settings_min);
        }

        // ── 1b. Visual Metadata & Tag Editor Layout Verification at 1360x860 & 960x620 ──
        ui.set_show_settings(false);
        ui.set_active_view(1);
        ui.set_detail_title("Fukujuu OL".into());
        ui.set_detail_manual_title("Fukujuu OL".into());
        ui.set_detail_manual_title_jp("[黒ゴマ製造工場 (ゴマゴリラ)] 服従OL".into());
        ui.set_detail_manual_source_url("https://nhentai.net/g/512345/".into());
        ui.set_detail_manual_lang_badge_index(0);
        ui.set_detail_manual_selected_ns_index(4); // 女性
        ui.set_detail_manual_tag_input(slint::SharedString::new());
        ui.set_detail_manual_batch_mode(false);

        let demo_tags = vec![
            doujinvault_core::model::TagInput {
                namespace: doujinvault_core::model::TagNamespace::Artist,
                name: "goma gorilla".to_string(),
                name_zh: None,
            },
            doujinvault_core::model::TagInput {
                namespace: doujinvault_core::model::TagNamespace::Group,
                name: "kurogoma seizou koujou".to_string(),
                name_zh: None,
            },
            doujinvault_core::model::TagInput {
                namespace: doujinvault_core::model::TagNamespace::Female,
                name: "big breasts".to_string(),
                name_zh: Some("巨乳".to_string()),
            },
            doujinvault_core::model::TagInput {
                namespace: doujinvault_core::model::TagNamespace::Female,
                name: "sole female".to_string(),
                name_zh: Some("單女".to_string()),
            },
            doujinvault_core::model::TagInput {
                namespace: doujinvault_core::model::TagNamespace::Female,
                name: "business suit".to_string(),
                name_zh: Some("西裝".to_string()),
            },
            doujinvault_core::model::TagInput {
                namespace: doujinvault_core::model::TagNamespace::Female,
                name: "stockings".to_string(),
                name_zh: Some("絲襪".to_string()),
            },
            doujinvault_core::model::TagInput {
                namespace: doujinvault_core::model::TagNamespace::Mixed,
                name: "bondage".to_string(),
                name_zh: Some("捆綁".to_string()),
            },
            doujinvault_core::model::TagInput {
                namespace: doujinvault_core::model::TagNamespace::Mixed,
                name: "uncensored".to_string(),
                name_zh: Some("無修正".to_string()),
            },
            doujinvault_core::model::TagInput {
                namespace: doujinvault_core::model::TagNamespace::Language,
                name: "chinese".to_string(),
                name_zh: Some("中文".to_string()),
            },
            doujinvault_core::model::TagInput {
                namespace: doujinvault_core::model::TagNamespace::Language,
                name: "translated".to_string(),
                name_zh: Some("翻譯".to_string()),
            },
            doujinvault_core::model::TagInput {
                namespace: doujinvault_core::model::TagNamespace::Category,
                name: "doujinshi".to_string(),
                name_zh: Some("同人誌".to_string()),
            },
        ];
        let demo_sugs = vec![
            doujinvault_core::model::Tag {
                id: 1,
                namespace: doujinvault_core::model::TagNamespace::Female,
                name: "glasses".to_string(),
                name_zh: "眼鏡".to_string(),
                book_count: 120,
            },
            doujinvault_core::model::Tag {
                id: 2,
                namespace: doujinvault_core::model::TagNamespace::Female,
                name: "pantyhose".to_string(),
                name_zh: "連褲襪".to_string(),
                book_count: 95,
            },
            doujinvault_core::model::Tag {
                id: 3,
                namespace: doujinvault_core::model::TagNamespace::Female,
                name: "office lady".to_string(),
                name_zh: "OL".to_string(),
                book_count: 88,
            },
            doujinvault_core::model::Tag {
                id: 4,
                namespace: doujinvault_core::model::TagNamespace::Female,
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
            ui_helpers::build_editor_suggestion_rows(
                &demo_sugs,
                doujinvault_core::model::TagNamespace::Female,
            ),
        )));
        ui.set_detail_show_manual_editor(true);

        let editor_std = render_window_frame(&sw, 1360, 860);
        let editor_min = render_window_frame(&sw, 960, 620);
        assert!(editor_std.iter().any(|p| p.r > 20 || p.g > 20 || p.b > 20));
        assert!(editor_min.iter().any(|p| p.r > 20 || p.g > 20 || p.b > 20));
        if let Some(ref dir) = out_dir {
            write_bmp_rgb(&dir.join("metadata_editor_1360x860.bmp"), 1360, 860, &editor_std);
            write_bmp_rgb(&dir.join("metadata_editor_960x620.bmp"), 960, 620, &editor_min);
        }
        ui.set_detail_show_manual_editor(false);

        // ── 2. Reader 1:1 Physical Pixel vs Old 1.25x Secondary-Resample Comparison ──
        ui.set_show_settings(false);
        ui.set_active_view(2);
        ui.set_reader_view_mode(1); // FitHeight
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

        // (A) Old pipeline: compute_prescale_width(1360, 1.0, 1.0) = 1700 => keeps 1600x2240 raw,
        // forcing Slint winit-software to downscale 1600x2240 -> 614x860 with no high-order filter!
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
        let frame_old = render_window_frame(&sw, 1360, 860);

        // (B) New 1:1 Lanczos3 + Off
        let new_lanczos = render_page_from_raw(
            &raw_manga,
            layout.target_phys_w,
            layout.target_phys_h,
            ReaderResizeFilter::Lanczos3,
            true,
            ReaderSharpenLevel::Off,
            64 * 1024 * 1024,
        )
        .unwrap();
        assert_eq!((new_lanczos.width, new_lanczos.height), (614, 860));
        ui.set_reader_primary_image(models::decoded_to_slint_image(&new_lanczos));
        let frame_lanczos = render_window_frame(&sw, 1360, 860);

        // (C) New 1:1 Mitchell + Off (anti-moiré screentone)
        let new_mitchell = render_page_from_raw(
            &raw_manga,
            layout.target_phys_w,
            layout.target_phys_h,
            ReaderResizeFilter::Mitchell,
            true,
            ReaderSharpenLevel::Off,
            64 * 1024 * 1024,
        )
        .unwrap();
        ui.set_reader_primary_image(models::decoded_to_slint_image(&new_mitchell));
        let frame_mitchell = render_window_frame(&sw, 1360, 860);

        // (D) New 1:1 Lanczos3 + Light Sharpen
        let new_sharp = render_page_from_raw(
            &raw_manga,
            layout.target_phys_w,
            layout.target_phys_h,
            ReaderResizeFilter::Lanczos3,
            true,
            ReaderSharpenLevel::Light,
            64 * 1024 * 1024,
        )
        .unwrap();
        ui.set_reader_primary_image(models::decoded_to_slint_image(&new_sharp));
        let frame_sharp = render_window_frame(&sw, 1360, 860);

        // Verify the 1:1 Lanczos3 frame genuinely differs from the old secondary-resampling frame
        // and preserves anti-aliased gray transitions on thin lines rather than harsh binary drops.
        let count_aa_grays = |frame: &[Rgb8Pixel]| -> usize {
            let mut n = 0usize;
            for y in 0..860usize {
                for x in 373..987usize {
                    let v = frame[y * 1360 + x].r;
                    if (35..=225).contains(&v) {
                        n += 1;
                    }
                }
            }
            n
        };
        let aa_old = count_aa_grays(&frame_old);
        let aa_new = count_aa_grays(&frame_lanczos);
        assert!(
            aa_new > aa_old,
            "1:1 Lanczos3 should retain far richer anti-aliased gray transitions than old Slint software resampling (new={aa_new}, old={aa_old})"
        );

        if let Some(ref dir) = out_dir {
            // Export 3x zoomed side-by-side comparison of the manga center-right region
            // (diagonal lines + speech bubble border + CJK strokes + screentone)
            let crop_x = 373 + 220; // inside the 614px centered page
            let crop_y = 260;
            let crop_w = 240usize;
            let crop_h = 300usize;
            let zoom = 3usize;
            let panels = [&frame_old, &frame_lanczos, &frame_mitchell, &frame_sharp];
            let gap = 12usize;
            let out_w = panels.len() * crop_w * zoom + (panels.len() - 1) * gap;
            let out_h = crop_h * zoom;
            let mut sheet = vec![Rgb8Pixel::new(224, 72, 104); out_w * out_h];
            for (pi, panel) in panels.iter().enumerate() {
                let x_off = pi * (crop_w * zoom + gap);
                for cy in 0..crop_h {
                    for cx in 0..crop_w {
                        let px = panel[(crop_y + cy) * 1360 + (crop_x + cx)];
                        for zy in 0..zoom {
                            for zx in 0..zoom {
                                sheet[(cy * zoom + zy) * out_w + (x_off + cx * zoom + zx)] = px;
                            }
                        }
                    }
                }
            }
            write_bmp_rgb(
                &dir.join("reader_compare_old_lanczos_mitchell_sharp_3x.bmp"),
                out_w as u32,
                out_h as u32,
                &sheet,
            );
            // Also export a 3x zoomed screentone region (left panel) comparing Old vs Lanczos3 vs Mitchell
            let tone_x = 373 + 50;
            let tone_y = 140;
            let tone_w = 220usize;
            let tone_h = 260usize;
            let tone_panels = [&frame_old, &frame_lanczos, &frame_mitchell];
            let tw = tone_panels.len() * tone_w * zoom + (tone_panels.len() - 1) * gap;
            let th = tone_h * zoom;
            let mut tone_sheet = vec![Rgb8Pixel::new(224, 72, 104); tw * th];
            for (pi, panel) in tone_panels.iter().enumerate() {
                let x_off = pi * (tone_w * zoom + gap);
                for cy in 0..tone_h {
                    for cx in 0..tone_w {
                        let px = panel[(tone_y + cy) * 1360 + (tone_x + cx)];
                        for zy in 0..zoom {
                            for zx in 0..zoom {
                                tone_sheet[(cy * zoom + zy) * tw + (x_off + cx * zoom + zx)] = px;
                            }
                        }
                    }
                }
            }
            write_bmp_rgb(
                &dir.join("screentone_compare_old_lanczos_mitchell_3x.bmp"),
                tw as u32,
                th as u32,
                &tone_sheet,
            );
        }

        // ── 3. VerticalStrip Mode: Jump to P.11 (index 10), Heterogeneous Heights & Scroll Sync ──
        let make_solid_page = |w: u32, h: u32, r: u8, g: u8, b: u8| -> DecodedImage {
            let mut rgba = Vec::with_capacity((w * h * 4) as usize);
            for _ in 0..(w * h) {
                rgba.push(r);
                rgba.push(g);
                rgba.push(b);
                rgba.push(255);
            }
            DecodedImage::from_rgba(w, h, rgba)
        };

        let strip_cache = std::sync::Arc::new(std::sync::Mutex::new(
            doujinvault_core::cache::PageCache::new(256 * 1024 * 1024),
        ));
        {
            let mut cache = strip_cache.lock().unwrap();
            for p in 0..20usize {
                let img = match p {
                    0 => make_solid_page(1100, 1562, 230, 40, 40),       // P.1: Red
                    4 => make_solid_page(1100, 770, 30, 70, 180),        // P.5: Wide spread Blue
                    10 => make_solid_page(1100, 1562, 30, 220, 70),      // P.11: Bright Green
                    1..=9 => make_solid_page(1100, 1562, 30, 50, 140),   // P.2..P.10: Dark Blue
                    _ => make_solid_page(1100, 1562, 120, 40, 160),      // P.12..P.20: Purple
                };
                cache.insert(p, img, None);
            }
        }

        let strip_model = models::StripPageModel::new(std::sync::Arc::clone(&strip_cache));
        ui.set_reader_strip_pages(slint::ModelRc::from(strip_model.clone()));
        ui.set_show_settings(false);
        ui.set_active_view(2);
        ui.set_reader_view_mode(3); // ViewMode::VerticalStrip
        ui.set_reader_dpi_scale(1.0);
        ui.set_reader_total_pages(20);
        ui.set_reader_current_page(10);

        strip_model.set_jump_focus(Some(10));
        strip_model.set_active(true);
        strip_model.set_page_count(20);

        let target_y_p11 = strip_model.page_offset_y(10, 1360.0, 1.0);
        assert!(
            target_y_p11 > 10_000.0,
            "P.11 offset should accumulate preceding 10 pages, got {target_y_p11}"
        );

        // Initial jump + deferred layout settle tick (mirrors BookOpened + follow-up timer)
        ui.invoke_scroll_reader_strip_to_page(10);
        let _first_pass = render_window_frame(&sw, 1360, 860);
        ui.invoke_scroll_reader_strip_to_page(10);
        strip_model.set_jump_focus(None);
        let frame_p11 = render_window_frame(&sw, 1360, 860);

        let actual_y = ui.invoke_get_reader_strip_scroll_y();
        let actual_content_h = ui.invoke_get_reader_strip_content_height();
        assert!(
            actual_y > 10_000.0,
            "ListView should scroll far down to P.11 (not stay at 0), got {actual_y}"
        );
        assert_eq!(
            ui.get_reader_current_page(),
            10,
            "current page must remain P.11 (index 10) and never reset to 0"
        );
        let center_p11 = frame_p11[430 * 1360 + 680];
        assert!(
            center_p11.g > 180 && center_p11.r < 80 && center_p11.b < 110,
            "Viewport center at P.11 must render P.11 (green), got {:?}",
            center_p11
        );
        assert_eq!(
            strip_model.page_at_listview_scroll(actual_y, actual_content_h, 860.0, 1360.0, 1.0),
            10
        );

        // Simulate P.10 (index 9, above P.11) decoding into a shorter wide spread (0.70 aspect)
        // and re-anchoring P.11 so the viewport stays locked onto P.11 without drifting to P.12.
        {
            let mut cache = strip_cache.lock().unwrap();
            cache.insert(9, make_solid_page(1100, 770, 40, 80, 200), None);
        }
        assert!(
            strip_model.notify_page_ready(9),
            "aspect ratio change on page 9 should be detected"
        );
        let adjusted_y_p11 = strip_model.page_offset_y(10, 1360.0, 1.0);
        assert!(
            (target_y_p11 - adjusted_y_p11 - 792.0).abs() <= 1.0,
            "offset for P.11 should decrease by 792px after page 9 shrinks"
        );
        ui.invoke_scroll_reader_strip_to_page(10);
        let frame_p11_reanchored = render_window_frame(&sw, 1360, 860);
        let center_reanchored = frame_p11_reanchored[430 * 1360 + 680];
        assert!(
            center_reanchored.g > 180 && center_reanchored.r < 80 && center_reanchored.b < 110,
            "Re-anchored P.11 viewport center must still render P.11 (green), got {:?}",
            center_reanchored
        );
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

        // Jump back to P.1 (index 0) and confirm red page renders
        ui.invoke_scroll_reader_strip_to_page(0);
        let frame_p1 = render_window_frame(&sw, 1360, 860);
        let center_p1 = frame_p1[430 * 1360 + 680];
        assert!(
            center_p1.r > 180 && center_p1.g < 80 && center_p1.b < 80,
            "Viewport center at P.1 must render P.1 (red), got {:?}",
            center_p1
        );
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

        // Verify jump-focus gating prevents stray P.1 decode requests during an uncached jump to P.11
        let empty_cache = std::sync::Arc::new(std::sync::Mutex::new(
            doujinvault_core::cache::PageCache::new(16 * 1024 * 1024),
        ));
        let gated_model = models::StripPageModel::new(empty_cache);
        let requested_pages = std::rc::Rc::new(std::cell::RefCell::new(Vec::<usize>::new()));
        {
            let req_log = std::rc::Rc::clone(&requested_pages);
            gated_model.set_requester(move |p| req_log.borrow_mut().push(p));
        }
        gated_model.set_jump_focus(Some(10));
        gated_model.set_page_count(20);
        use slint::Model as _;
        let _ = gated_model.row_data(0);
        let _ = gated_model.row_data(10);
        assert_eq!(
            *requested_pages.borrow(),
            vec![10],
            "jump focus around P.11 should suppress stray page 0 requests while allowing P.11"
        );
        gated_model.set_jump_focus(None);
        let _ = gated_model.row_data(0);
        assert_eq!(
            *requested_pages.borrow(),
            vec![10, 0],
            "releasing jump focus should allow normal on-demand loading of page 0"
        );

        // ── 4. Unified DetailView: Seamless Mouse-Wheel Scroll from Metadata to Thumbnails ──
        let (dthumb_tx, dthumb_rx) = crossbeam_channel::unbounded::<workers::DetailThumbRequest>();
        let detail_thumbs = models::DetailThumbRowModel::new(dthumb_tx);
        detail_thumbs.reset(48, 7); // 8 rows x 6 cols = 48 pages
        for p in 0..48usize {
            let color = if p < 24 { (35, 190, 95) } else { (235, 165, 35) };
            detail_thumbs.on_page_thumb_ready(7, p, make_solid_page(180, 240, color.0, color.1, color.2));
        }

        let scroll_events = std::rc::Rc::new(std::cell::RefCell::new(Vec::<(f32, f32, f32)>::new()));
        {
            let log = std::rc::Rc::clone(&scroll_events);
            let model_ref = std::rc::Rc::clone(&detail_thumbs);
            ui.on_detail_scrolled(move |sy, vh, gy| {
                log.borrow_mut().push((sy, vh, gy));
                model_ref.update_visible_window(sy, vh, gy);
            });
        }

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
                    .map(|(i, t)| doujinvault_core::model::Tag {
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

        let detail_top_1360 = render_window_frame(&sw, 1360, 860);
        let detail_top_960 = render_window_frame(&sw, 960, 620);
        let detail_top = render_window_frame(&sw, 1360, 860);

        // Dispatch a real mouse wheel scroll directly over the upper metadata region (x=680, y=260).
        // With the unified ScrollView, scrolling over metadata flows smoothly down into page thumbnails.
        sw.dispatch_event(slint::platform::WindowEvent::PointerScrolled {
            position: slint::LogicalPosition::new(680.0, 260.0),
            delta_x: 0.0,
            delta_y: -520.0,
        });
        let detail_scrolled_frame = render_window_frame(&sw, 1360, 860);

        assert!(
            detail_scrolled_frame != detail_top,
            "Mouse wheel over metadata must scroll the unified DetailView"
        );
        let last_scroll_y = scroll_events
            .borrow()
            .last()
            .map(|(sy, _, _)| *sy)
            .unwrap_or(0.0);
        assert!(
            last_scroll_y > 300.0,
            "Unified DetailView should report scroll_y > 300px after wheel down over metadata, got {last_scroll_y}"
        );
        // Verify green thumbnail tiles (rows 0..3) actually scrolled up into the middle of the viewport
        let green_thumb_pixels = detail_scrolled_frame
            .iter()
            .skip(120 * 1360)
            .take(500 * 1360)
            .filter(|p| p.g > 160 && p.r < 70 && p.b < 130)
            .count();
        assert!(
            green_thumb_pixels > 50_000,
            "Scrolling down from metadata must bring page thumbnail previews smoothly into main viewport (green_px={green_thumb_pixels})"
        );

        // Verify viewport-aware lazy thumbnail gating on an uncached 300-page (50-row) book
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
        assert!(
            !requested_initial.is_empty() && requested_initial.len() <= 24,
            "Initial open of 300-page book should only decode leading rows (<=24 pages), requested {}",
            requested_initial.len()
        );
        // Scrolling deep down into thumbnails triggers on-demand decode for newly visible rows
        detail_thumbs.update_visible_window(3000.0, 800.0, 560.0);
        let mut requested_deep = Vec::new();
        while let Ok(req) = dthumb_rx.try_recv() {
            if let workers::DetailThumbRequest::DecodePage { page_index, .. } = req {
                requested_deep.push(page_index);
            }
        }
        assert!(
            requested_deep.iter().any(|&p| p >= 60),
            "Scrolling down into thumbnails should lazily decode deep rows, got {:?}",
            requested_deep
        );

        if let Some(ref dir) = out_dir {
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
                &detail_scrolled_frame,
            );
        }
    }
}
