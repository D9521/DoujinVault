//! WebP cover thumbnail generation, cache statistics, orphan cleanup, and quality rebuilds.

use crate::archive::{PagePayload, open_book, sha1_hex};
use crate::cache::encode_cover_webp_with_preset;
use crate::db::{BookThumbRow, Database};
use crate::error::CoreError;
use crate::model::ThumbQualityPreset;
use crossbeam_channel::Sender;
use std::collections::HashSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use walkdir::WalkDir;

static TMP_FILE_SEQ: AtomicU64 = AtomicU64::new(0);

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ThumbCacheStats {
    pub file_count: usize,
    pub total_bytes: u64,
    pub orphan_count: usize,
    pub orphan_bytes: u64,
}

#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct CleanupThumbsReport {
    pub removed_files: usize,
    pub freed_bytes: u64,
}

#[derive(Debug, Clone)]
pub struct RebuildThumbsProgress {
    pub processed: usize,
    pub total: usize,
    pub rebuilt: usize,
    pub failed: usize,
    pub current_file: String,
}

#[derive(Debug, Clone, Default)]
pub struct RebuildThumbsReport {
    pub total: usize,
    pub rebuilt: usize,
    pub failed: usize,
    pub cancelled: bool,
    pub warnings: Vec<String>,
}

pub(super) fn compute_cover_sha1(payload: &PagePayload) -> String {
    match payload {
        PagePayload::Encoded(bytes) => sha1_hex(bytes),
        PagePayload::Rgba { pixels, .. } => sha1_hex(pixels),
    }
}

pub(super) fn write_webp_thumbnail(
    cover_sha1: &str,
    payload: PagePayload,
    thumbs_dir: &Path,
    preset: ThumbQualityPreset,
    overwrite: bool,
) -> Option<String> {
    if cover_sha1.len() < 4 || !cover_sha1.is_ascii() {
        return None;
    }
    let shard = &cover_sha1[0..2];
    let rel = format!("{shard}/{cover_sha1}.webp");
    let full_path = thumbs_dir.join(shard).join(format!("{cover_sha1}.webp"));
    if !overwrite && full_path.is_file() {
        return Some(rel);
    }

    let webp_bytes = encode_cover_webp_with_preset(payload, preset).ok()?;
    if let Some(parent) = full_path.parent() {
        let _ = std::fs::create_dir_all(parent);
    }

    let seq = TMP_FILE_SEQ.fetch_add(1, Ordering::Relaxed);
    let tmp_name = format!("{cover_sha1}.{}.{seq}.tmp", std::process::id());
    let tmp_path = full_path.with_file_name(tmp_name);
    if std::fs::write(&tmp_path, &webp_bytes).is_ok() {
        if std::fs::rename(&tmp_path, &full_path).is_err() {
            let _ = std::fs::remove_file(&tmp_path);
            std::fs::write(&full_path, &webp_bytes).ok()?;
        }
    } else {
        std::fs::write(&full_path, &webp_bytes).ok()?;
    }
    Some(rel)
}

fn walk_thumb_files(thumbs_dir: &Path) -> Vec<(PathBuf, String, u64)> {
    if !thumbs_dir.is_dir() {
        return Vec::new();
    }
    let mut out = Vec::new();
    for entry in WalkDir::new(thumbs_dir)
        .follow_links(false)
        .into_iter()
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        let rel = entry
            .path()
            .strip_prefix(thumbs_dir)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        out.push((entry.into_path(), rel, size));
    }
    out
}

/// Inspect disk usage of `thumbs_dir` and count unreferenced (orphan) thumbnail files.
pub fn compute_thumb_cache_stats(
    thumbs_dir: &Path,
    referenced_rel_paths: &HashSet<String>,
) -> ThumbCacheStats {
    let mut stats = ThumbCacheStats::default();
    for (_, rel, size) in walk_thumb_files(thumbs_dir) {
        stats.file_count += 1;
        stats.total_bytes = stats.total_bytes.saturating_add(size);
        if !referenced_rel_paths.contains(&rel) {
            stats.orphan_count += 1;
            stats.orphan_bytes = stats.orphan_bytes.saturating_add(size);
        }
    }
    stats
}

/// Delete unreferenced thumbnail files in `thumbs_dir` and prune empty shard subdirectories.
pub fn cleanup_orphan_thumbnails(
    thumbs_dir: &Path,
    referenced_rel_paths: &HashSet<String>,
) -> Result<CleanupThumbsReport, CoreError> {
    let mut report = CleanupThumbsReport::default();
    if !thumbs_dir.is_dir() {
        return Ok(report);
    }

    for (path, rel, size) in walk_thumb_files(thumbs_dir) {
        if !referenced_rel_paths.contains(&rel) && std::fs::remove_file(&path).is_ok() {
            report.removed_files += 1;
            report.freed_bytes = report.freed_bytes.saturating_add(size);
        }
    }

    if let Ok(entries) = std::fs::read_dir(thumbs_dir) {
        for entry in entries.flatten() {
            let p = entry.path();
            if p.is_dir() {
                let _ = std::fs::remove_dir(&p);
            }
        }
    }

    Ok(report)
}

/// Rebuild WebP cover thumbnails for all existing books in `db` using `preset`.
pub fn rebuild_thumbnails(
    db: &Database,
    thumbs_dir: &Path,
    preset: ThumbQualityPreset,
    progress_tx: Option<&Sender<RebuildThumbsProgress>>,
    cancel: Option<&Arc<AtomicBool>>,
) -> Result<RebuildThumbsReport, CoreError> {
    std::fs::create_dir_all(thumbs_dir)?;
    let books = db.list_all_books_for_thumbs()?;
    let total = books.len();
    let mut report = RebuildThumbsReport {
        total,
        ..Default::default()
    };
    let mut rebuilt_hashes: HashSet<String> = HashSet::with_capacity(total);

    for (idx, book) in books.iter().enumerate() {
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            report.cancelled = true;
            break;
        }

        let path = PathBuf::from(&book.file_path);
        let file_name = path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| book.file_path.clone());

        match rebuild_single_book_thumb(db, book, &path, thumbs_dir, preset, &mut rebuilt_hashes) {
            Ok(()) => report.rebuilt += 1,
            Err(warn) => {
                report.failed += 1;
                report.warnings.push(warn);
            }
        }
        emit_rebuild_progress(progress_tx, idx + 1, &report, &file_name);
    }

    Ok(report)
}

fn rebuild_single_book_thumb(
    db: &Database,
    book: &BookThumbRow,
    path: &Path,
    thumbs_dir: &Path,
    preset: ThumbQualityPreset,
    rebuilt_hashes: &mut HashSet<String>,
) -> Result<(), String> {
    if book.cover_sha1.len() >= 4
        && book.cover_sha1.is_ascii()
        && rebuilt_hashes.contains(&book.cover_sha1)
    {
        let expected_rel = format!("{}/{}.webp", &book.cover_sha1[0..2], book.cover_sha1);
        if book.thumb_rel_path != expected_rel {
            db.update_book_thumb_info(book.id, &book.cover_sha1, &expected_rel)
                .map_err(|e| format!("更新資料庫縮圖路徑失敗 {}: {e}", path.display()))?;
        }
        return Ok(());
    }

    let payload = open_book(path)
        .and_then(|mut container| {
            let idx =
                (book.cover_page_index as usize).min(container.page_count().saturating_sub(1));
            if idx == 0 {
                container.cover_payload(preset.width())
            } else {
                container.load_page(idx, preset.width(), 0)
            }
        })
        .map_err(|e| format!("{}: {e}", path.display()))?;

    let cover_sha1 = compute_cover_sha1(&payload);
    let rel = write_webp_thumbnail(&cover_sha1, payload, thumbs_dir, preset, true)
        .ok_or_else(|| format!("縮圖解碼或編碼失敗: {}", path.display()))?;

    rebuilt_hashes.insert(cover_sha1.clone());
    if book.cover_sha1 != cover_sha1 || book.thumb_rel_path != rel {
        db.update_book_thumb_info(book.id, &cover_sha1, &rel)
            .map_err(|e| format!("更新資料庫縮圖資訊失敗 {}: {e}", path.display()))?;
    }
    Ok(())
}

/// Set an arbitrary page as the book's cover thumbnail and persist `(cover_page_index, cover_sha1, thumb_rel_path)` (`#14`).
pub fn set_book_cover_page(
    db: &Database,
    book_id: i64,
    page_index: usize,
    thumbs_dir: &Path,
    preset: ThumbQualityPreset,
) -> Result<String, CoreError> {
    std::fs::create_dir_all(thumbs_dir)?;
    let detail = db.get_book_detail(book_id)?;
    let path = PathBuf::from(&detail.file_path);
    let mut container = open_book(&path)?;
    let clamped = page_index.min(container.page_count().saturating_sub(1));
    let payload = if clamped == 0 {
        container.cover_payload(preset.width())?
    } else {
        container.load_page(clamped, preset.width(), 0)?
    };
    let cover_sha1 = compute_cover_sha1(&payload);
    let rel =
        write_webp_thumbnail(&cover_sha1, payload, thumbs_dir, preset, true).ok_or_else(|| {
            CoreError::Cache(crate::error::CacheError::WebpEncode(
                "無法產生封面縮圖".to_string(),
            ))
        })?;
    db.update_book_cover_page(book_id, clamped as u32, &cover_sha1, &rel)?;
    Ok(rel)
}

fn emit_rebuild_progress(
    tx: Option<&Sender<RebuildThumbsProgress>>,
    processed: usize,
    report: &RebuildThumbsReport,
    current_file: &str,
) {
    if let Some(sender) = tx {
        let _ = sender.try_send(RebuildThumbsProgress {
            processed,
            total: report.total,
            rebuilt: report.rebuilt,
            failed: report.failed,
            current_file: current_file.to_string(),
        });
    }
}
