//! Built-in `--audit-bench` quantitative benchmark & memory audit runner for Phase 4.
//!
//! Runs inside the compiled Release binary (`windows_subsystem = "windows"`) to measure
//! real Win32 Working Set, Private Bytes, and OS Handle Count across:
//! 1. 20,000-book SQLite cold-start, multi-tag filtering, and 120-item ThumbCache scrolling
//! 2. Continuous reading of 200 high-res (3000x4200) pages through SIMD prescale + 256 MB PageCache
//! 3. Reader exit memory & file handle reclamation

use crate::win_platform;
use doujinvault_core::archive::PagePayload;
use doujinvault_core::cache::{
    DecodedImage, PageCache, ThumbCache, compute_prescale_width, compute_reader_page_layout,
    decode_and_prescale, encode_cover_webp_with_preset, render_page_from_raw,
};
use doujinvault_core::db::Database;
use doujinvault_core::db::query::SearchQuery;
use doujinvault_core::model::{
    LibraryScope, ReaderResizeFilter, ReaderSharpenLevel, SortOrder, ThumbQualityPreset, ViewMode,
};
use slint::{Rgba8Pixel, SharedPixelBuffer};
use std::fmt::Write as _;
use std::path::Path;
use std::time::Instant;

fn mb(bytes: u64) -> f64 {
    (bytes as f64) / (1024.0 * 1024.0)
}

pub fn run_audit_benchmark(out_file: Option<&Path>) -> anyhow::Result<()> {
    let mut report = String::new();
    let _ = writeln!(report, "============================================================");
    let _ = writeln!(report, "  DoujinVault Release Quantitative Benchmark & Memory Audit ");
    let _ = writeln!(report, "============================================================");

    let baseline = win_platform::query_process_memory();
    let _ = writeln!(
        report,
        "[0] Process Baseline        | WS={:.2} MB | Private={:.2} MB | Handles={}",
        mb(baseline.working_set_bytes),
        mb(baseline.private_bytes),
        baseline.handle_count
    );

    // ── Benchmark 1: 20,000-Book Cold Start + Tag Query + Virtualized Grid ───
    let tmp_dir = std::env::temp_dir().join("doujinvault_release_audit");
    let _ = std::fs::remove_dir_all(&tmp_dir);
    std::fs::create_dir_all(&tmp_dir)?;
    let db_path = tmp_dir.join("audit_20k.sqlite");

    {
        let db = Database::open(&db_path)?;
        db.seed_benchmark_library(20_000)?;
    }

    // Measure cold start: open 20k SQLite + load initial grid
    let cold_start = Instant::now();
    let db = Database::open(&db_path)?;
    let all_q = SearchQuery::parse("", LibraryScope::All, SortOrder::ImportedDesc);
    let (books, total) = db.query_books(&all_q, 20_000, 0)?;
    let cold_ms = cold_start.elapsed().as_secs_f64() * 1000.0;

    // Simulate scrolling through 20k grid filling ThumbCache to its 120-cover cap (220x312 RGBA)
    let mut thumb_cache = ThumbCache::new(ThumbCache::DEFAULT_CAPACITY);
    for id in 0..300_i64 {
        let pixels = vec![120u8; 220 * 312 * 4];
        thumb_cache.insert(id, DecodedImage::from_rgba(220, 312, pixels));
    }

    // Measure multi-tag + Chinese + exclusion query latency on 20k SQLite (Release)
    let tag_q = SearchQuery::parse(
        "female:眼鏡 artist:artist_000 -male:yaoi language:中文",
        LibraryScope::All,
        SortOrder::ImportedDesc,
    );
    let _ = db.query_books(&tag_q, 60, 0)?; // warm
    let t_q = Instant::now();
    let (tag_rows, tag_total) = db.query_books(&tag_q, 60, 0)?;
    let tag_ms = t_q.elapsed().as_secs_f64() * 1000.0;

    // Also measure 2-char CJK fallback query latency in Release
    let cjk_q = SearchQuery::parse("純愛", LibraryScope::All, SortOrder::ImportedDesc);
    let t_cjk = Instant::now();
    let (_cjk_rows, cjk_total) = db.query_books(&cjk_q, 60, 0)?;
    let cjk_ms = t_cjk.elapsed().as_secs_f64() * 1000.0;

    let lib_snap = win_platform::query_process_memory();
    let _ = writeln!(
        report,
        "[1] 20k Library Cold-Start  | time={cold_ms:.2} ms | loaded={} (total={total}) | multi-tag={tag_ms:.2} ms (hits={tag_total}, page={}) | 2-char CJK={cjk_ms:.2} ms (hits={cjk_total})",
        books.len(),
        tag_rows.len()
    );
    let _ = writeln!(
        report,
        "    Library Idle (120 Thumbs) | WS={:.2} MB | Private={:.2} MB | Handles={} | ThumbPool={:.2} MB",
        mb(lib_snap.working_set_bytes),
        mb(lib_snap.private_bytes),
        lib_snap.handle_count,
        mb(thumb_cache.total_bytes() as u64)
    );

    // ── Benchmark 2: 200 High-Res (3000x4200) Pages Continuous Flip ──────────
    // Open a real book archive handle to audit OS handle reclamation on reader exit.
    let active_book_file_path = tmp_dir.join("active_book.cbz");
    std::fs::write(&active_book_file_path, b"PK\x05\x06\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00\x00")?;
    let mut open_book_handles: Vec<std::fs::File> = (0..4)
        .map(|_| std::fs::File::open(&active_book_file_path))
        .collect::<Result<Vec<_>, _>>()?;

    let cap_bytes = 256 * 1024 * 1024;
    let mut page_cache = PageCache::new(cap_bytes);
    let target_w = compute_prescale_width(1280, 1.0, 1.0); // 1600px

    let mut peak_ws = 0u64;
    let mut peak_private = 0u64;
    let mut steady_ws = 0u64;
    let mut steady_private = 0u64;
    let mut last_slint_buf: Option<SharedPixelBuffer<Rgba8Pixel>> = None;

    let flip_start = Instant::now();
    for page_idx in 0..200_usize {
        // Simulate raw decoded 3000x4200 RGBA page (~50.4 MB raw) -> SIMD prescale -> 1600x2240 (~14.3 MB)
        let raw_3000x4200 = vec![(page_idx & 0xFF) as u8; 3000 * 4200 * 4];
        let prescaled = decode_and_prescale(
            PagePayload::Rgba {
                width: 3000,
                height: 4200,
                pixels: raw_3000x4200,
            },
            target_w,
        )?;
        let buf = SharedPixelBuffer::<Rgba8Pixel>::clone_from_slice(
            &prescaled.rgba,
            prescaled.width,
            prescaled.height,
        );
        last_slint_buf = Some(buf);
        page_cache.insert(page_idx, prescaled, Some(page_idx));

        assert!(page_cache.current_bytes() <= cap_bytes);
        if page_idx % 20 == 19 || page_idx == 199 {
            let snap = win_platform::query_process_memory();
            peak_ws = peak_ws.max(snap.working_set_bytes);
            peak_private = peak_private.max(snap.private_bytes);
            steady_ws = snap.working_set_bytes;
            steady_private = snap.private_bytes;
        }
    }
    let flip_elapsed_ms = flip_start.elapsed().as_secs_f64() * 1000.0;
    let reader_end_snap = win_platform::query_process_memory();
    let _ = writeln!(
        report,
        "[2] 200x (3000x4200) Flips  | total={flip_elapsed_ms:.1} ms ({:.2} ms/page) | PageCache={:.2} MB / 256 MB",
        flip_elapsed_ms / 200.0,
        mb(page_cache.current_bytes() as u64)
    );
    let _ = writeln!(
        report,
        "    Reader Peak / Steady    | Peak WS={:.2} MB (Private={:.2} MB) | Steady WS={:.2} MB (Private={:.2} MB) | Handles={}",
        mb(peak_ws),
        mb(peak_private),
        mb(steady_ws),
        mb(steady_private),
        reader_end_snap.handle_count
    );

    // ── Benchmark 3: Exit Reader -> Drop Container + Clear PageCache + Trim ──
    open_book_handles.clear();
    drop(last_slint_buf);
    page_cache.clear();
    win_platform::trim_process_memory();
    let after_exit = win_platform::query_process_memory();
    let _ = writeln!(
        report,
        "[3] After Reader Exit       | WS={:.2} MB | Private={:.2} MB | Handles={} (delta={}) | PageCache={} bytes",
        mb(after_exit.working_set_bytes),
        mb(after_exit.private_bytes),
        after_exit.handle_count,
        (after_exit.handle_count as i64) - (reader_end_snap.handle_count as i64),
        page_cache.current_bytes()
    );

    // ── Benchmark 4: Lanczos3 + WebP Thumbnail Preset Comparison (1400x2000) ──
    let cover_w = 1400u32;
    let cover_h = 2000u32;
    let mut synthetic_manga = vec![255u8; (cover_w * cover_h * 4) as usize];
    for y in 0..cover_h {
        for x in 0..cover_w {
            let idx = ((y * cover_w + x) * 4) as usize;
            // Realistic mix of manga line-art borders, screentone dots, and color gradients
            let line = (x % 47 == 0 || y % 61 == 0 || ((x + y) % 89 == 0)) as u8;
            let tone = (((x / 3) ^ (y / 3)) & 1) as u8;
            let r = if line == 1 { 20 } else { ((x * 255 / cover_w) as u8).saturating_sub(tone * 35) };
            let g = if line == 1 { 22 } else { ((y * 255 / cover_h) as u8).saturating_sub(tone * 25) };
            let b = if line == 1 { 30 } else { (((x ^ y) & 0xFF) as u8 / 2).saturating_add(90) };
            synthetic_manga[idx] = r;
            synthetic_manga[idx + 1] = g;
            synthetic_manga[idx + 2] = b;
            synthetic_manga[idx + 3] = 255;
        }
    }
    let _ = writeln!(report, "[4] Lanczos3 WebP Thumbnails (1400x2000 manga cover x 10 runs)");
    for preset in [
        ThumbQualityPreset::Compact,
        ThumbQualityPreset::StandardHd,
        ThumbQualityPreset::UltraHd,
    ] {
        let runs = 10usize;
        let mut total_bytes = 0usize;
        let t0 = Instant::now();
        for _ in 0..runs {
            let webp = encode_cover_webp_with_preset(
                PagePayload::Rgba {
                    width: cover_w,
                    height: cover_h,
                    pixels: synthetic_manga.clone(),
                },
                preset,
            )?;
            total_bytes += webp.len();
        }
        let avg_ms = t0.elapsed().as_secs_f64() * 1000.0 / (runs as f64);
        let avg_kb = (total_bytes as f64) / (runs as f64) / 1024.0;
        let _ = writeln!(
            report,
            "    {:<12} ({}px / Q{:>2}) | avg_size={avg_kb:.1} KB | avg_encode={avg_ms:.2} ms",
            preset.as_str(),
            preset.width(),
            preset.webp_quality() as u32
        );
    }

    // ── Benchmark 5: 1:1 Physical-Pixel Reader Pipeline (Filters & Sharpen) ──
    let raw_page = DecodedImage::from_rgba(cover_w, cover_h, synthetic_manga);
    let layout_1to1 = compute_reader_page_layout(
        cover_w,
        cover_h,
        1360.0,
        860.0,
        1.5,
        ViewMode::FitHeight,
        1.0,
        false,
    );
    let _ = writeln!(
        report,
        "[5] 1:1 Reader Pipeline ({}x{} -> {}x{} @ 150% DPI FitHeight, x 10 runs)",
        cover_w, cover_h, layout_1to1.target_phys_w, layout_1to1.target_phys_h
    );
    for (label, filter, sharpen) in [
        ("Lanczos3 + Off", ReaderResizeFilter::Lanczos3, ReaderSharpenLevel::Off),
        ("Mitchell + Off", ReaderResizeFilter::Mitchell, ReaderSharpenLevel::Off),
        ("CatmullRom + Off", ReaderResizeFilter::CatmullRom, ReaderSharpenLevel::Off),
        ("Lanczos3 + Light", ReaderResizeFilter::Lanczos3, ReaderSharpenLevel::Light),
        ("Lanczos3 + Medium", ReaderResizeFilter::Lanczos3, ReaderSharpenLevel::Medium),
    ] {
        let runs = 10usize;
        let t0 = Instant::now();
        for _ in 0..runs {
            let _ = render_page_from_raw(
                &raw_page,
                layout_1to1.target_phys_w,
                layout_1to1.target_phys_h,
                filter,
                true,
                sharpen,
                64 * 1024 * 1024,
            )?;
        }
        let avg_ms = t0.elapsed().as_secs_f64() * 1000.0 / (runs as f64);
        let _ = writeln!(report, "    {:<18} | avg_render={avg_ms:.2} ms/page", label);
    }

    drop(db);
    let _ = std::fs::remove_dir_all(&tmp_dir);

    print!("{report}");
    if let Some(path) = out_file {
        std::fs::write(path, &report)?;
    }
    Ok(())
}
