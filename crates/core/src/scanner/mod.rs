//! Incremental library directory scanner, WebP thumbnail generator, and
//! explicit opt-in `.zip` -> `.cbz` atomic batch renamer.

use crate::archive::{PagePayload, open_book, sha1_hex};
use crate::cache::encode_cover_webp_with_preset;
use crate::db::{Database, NewBookRecord};
use crate::error::{ArchiveError, CoreError};
use crate::metadata::filename_parser::{fuse_with_embedded_meta, parse_doujin_filename};
use crate::model::{BookFormat, MetadataStatus, TagNamespace, ThumbQualityPreset};
use crossbeam_channel::Sender;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;
use walkdir::WalkDir;

#[derive(Debug, Clone)]
pub struct ScanProgress {
    pub processed: usize,
    pub total_discovered: usize,
    pub added_or_updated: usize,
    pub skipped_unchanged: usize,
    pub current_file: String,
}

#[derive(Debug, Clone, Default)]
pub struct ScanReport {
    pub total_discovered: usize,
    pub added_or_updated: usize,
    pub skipped_unchanged: usize,
    pub removed_missing: usize,
    pub warnings: Vec<String>,
}

#[derive(Debug, Clone, Default)]
pub struct RenameZipReport {
    pub total_candidates: usize,
    pub renamed: usize,
    pub skipped_conflicts: usize,
    pub errors: Vec<String>,
}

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

/// Resolve persistent data directory:
/// - Portable mode: `<exe_dir>/data` if `<exe_dir>/portable` or `<exe_dir>/data` exists
/// - Standard Windows mode: `%LOCALAPPDATA%\DoujinVault`
pub fn resolve_data_dir() -> PathBuf {
    if let Ok(exe) = std::env::current_exe()
        && let Some(exe_dir) = exe.parent()
    {
        let portable_marker = exe_dir.join("portable");
        let portable_data = exe_dir.join("data");
        if portable_marker.exists() || portable_data.is_dir() {
            return portable_data;
        }
    }

    if let Some(local_app_data) = std::env::var_os("LOCALAPPDATA") {
        return PathBuf::from(local_app_data).join("DoujinVault");
    }

    PathBuf::from("data")
}

/// Incrementally scan configured library root folders (`path + mtime + size` diffing)
/// using the default HD thumbnail quality preset (`StandardHd`: 520px / Q88).
pub fn scan_library_roots(
    db: &mut Database,
    roots: &[PathBuf],
    thumbs_dir: &Path,
    translation_dict: Option<&HashMap<(TagNamespace, String), String>>,
    progress_tx: Option<&Sender<ScanProgress>>,
    cancel: Option<&Arc<AtomicBool>>,
) -> Result<ScanReport, CoreError> {
    scan_library_roots_with_quality(
        db,
        roots,
        thumbs_dir,
        ThumbQualityPreset::StandardHd,
        translation_dict,
        progress_tx,
        cancel,
    )
}

/// Incrementally scan configured library root folders with a chosen `ThumbQualityPreset`.
pub fn scan_library_roots_with_quality(
    db: &mut Database,
    roots: &[PathBuf],
    thumbs_dir: &Path,
    thumb_preset: ThumbQualityPreset,
    translation_dict: Option<&HashMap<(TagNamespace, String), String>>,
    progress_tx: Option<&Sender<ScanProgress>>,
    cancel: Option<&Arc<AtomicBool>>,
) -> Result<ScanReport, CoreError> {
    std::fs::create_dir_all(thumbs_dir)?;
    let fingerprints = db.file_fingerprints()?;

    // Phase 1: discover all candidate book files across roots
    let mut discovered: Vec<(PathBuf, BookFormat)> = Vec::new();
    let mut valid_roots: Vec<PathBuf> = Vec::new();
    for root in roots {
        if !root.is_dir() {
            continue;
        }
        valid_roots.push(root.clone());
        for entry in WalkDir::new(root).follow_links(false).into_iter().flatten() {
            if !entry.file_type().is_file() {
                continue;
            }
            if let Some(fmt) = BookFormat::from_path(entry.path()) {
                discovered.push((entry.into_path(), fmt));
            }
        }
    }

    let mut report = ScanReport {
        total_discovered: discovered.len(),
        ..Default::default()
    };

    let mut seen_paths: HashSet<String> = HashSet::with_capacity(discovered.len());

    for (idx, (path, fmt)) in discovered.iter().enumerate() {
        if let Some(flag) = cancel
            && flag.load(Ordering::Acquire)
        {
            break;
        }

        let path_str = normalize_path_str(path);
        seen_paths.insert(path_str.clone());

        let meta = match std::fs::metadata(path) {
            Ok(m) => m,
            Err(e) => {
                report.warnings.push(format!("{}: {e}", path.display()));
                continue;
            }
        };

        let file_size = meta.len();
        let mtime_secs = meta
            .modified()
            .ok()
            .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
            .map(|d| d.as_secs() as i64)
            .unwrap_or(0);

        // Incremental skip if (mtime_secs, file_size) is unchanged
        if let Some(fp) = fingerprints.get(&path_str)
            && fp.mtime_secs == mtime_secs
            && fp.file_size == file_size
        {
            report.skipped_unchanged += 1;
            emit_progress(progress_tx, idx + 1, &report, path);
            continue;
        }

        match process_single_book(
            path,
            *fmt,
            file_size,
            mtime_secs,
            thumbs_dir,
            thumb_preset,
            translation_dict,
        ) {
            Ok(rec) => {
                db.upsert_book(&rec)?;
                report.added_or_updated += 1;
            }
            Err(ArchiveError::PdfiumNotAvailable { .. }) => {
                report.warnings.push(format!(
                    "略過 PDF（缺少 pdfium.dll）: {}",
                    path.display()
                ));
            }
            Err(e) => {
                report.warnings.push(format!("{}: {e}", path.display()));
            }
        }

        emit_progress(progress_tx, idx + 1, &report, path);
    }

    // Prune DB records that belong to scanned valid roots but no longer exist on disk
    if !cancel.is_some_and(|c| c.load(Ordering::Acquire)) && !valid_roots.is_empty() {
        let root_prefixes: Vec<String> = valid_roots
            .iter()
            .map(|r| {
                let mut s = normalize_path_str(r);
                if !s.ends_with('\\') && !s.ends_with('/') {
                    s.push('\\');
                }
                s.to_ascii_lowercase()
            })
            .collect();

        let missing_ids: Vec<i64> = fingerprints
            .iter()
            .filter(|(p, _)| {
                let low = p.to_ascii_lowercase();
                root_prefixes.iter().any(|pref| low.starts_with(pref)) && !seen_paths.contains(*p)
            })
            .map(|(_, fp)| fp.id)
            .collect();

        if !missing_ids.is_empty() {
            report.removed_missing = db.delete_books_by_ids(&missing_ids)?;
        }
    }

    Ok(report)
}

fn process_single_book(
    path: &Path,
    fmt: BookFormat,
    file_size: u64,
    mtime_secs: i64,
    thumbs_dir: &Path,
    thumb_preset: ThumbQualityPreset,
    translation_dict: Option<&HashMap<(TagNamespace, String), String>>,
) -> Result<NewBookRecord, ArchiveError> {
    let mut container = open_book(path)?;
    let page_count = container.page_count() as u32;
    let embedded = container.embedded_metadata();
    let cover_payload = container.cover_payload(thumb_preset.width())?;

    let cover_sha1 = match &cover_payload {
        PagePayload::Encoded(bytes) => sha1_hex(bytes),
        PagePayload::Rgba { pixels, .. } => sha1_hex(pixels),
    };

    let thumb_rel_path =
        write_webp_thumbnail(&cover_sha1, cover_payload, thumbs_dir, thumb_preset, false)
            .unwrap_or_default();

    let raw_filename = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut parsed = fuse_with_embedded_meta(parse_doujin_filename(&raw_filename), embedded.as_ref());

    if let Some(dict) = translation_dict {
        for tag in &mut parsed.tags {
            if let Some(zh) = dict.get(&(tag.namespace, tag.name.clone())) {
                tag.name_zh = Some(zh.clone());
            }
        }
    }

    let status = if parsed.artists.is_empty() && parsed.parody.is_none() && embedded.is_none() {
        MetadataStatus::Unmatched
    } else {
        MetadataStatus::Tier0
    };

    Ok(NewBookRecord {
        file_path: normalize_path_str(path),
        file_format: fmt,
        file_size,
        mtime_secs,
        raw_filename,
        title: parsed.title,
        title_jp: parsed.title_jp,
        title_norm: parsed.title_norm,
        page_count,
        cover_sha1,
        thumb_rel_path,
        language_badge: parsed.language_badge,
        metadata_status: status,
        source_url: String::new(),
        tags: parsed.tags,
    })
}

fn write_webp_thumbnail(
    cover_sha1: &str,
    payload: PagePayload,
    thumbs_dir: &Path,
    preset: ThumbQualityPreset,
    overwrite: bool,
) -> Option<String> {
    if cover_sha1.len() < 4 {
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
    let tmp_path = full_path.with_extension("webp.tmp");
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

/// Inspect disk usage of `thumbs_dir` and count unreferenced (orphan) thumbnail files.
pub fn compute_thumb_cache_stats(
    thumbs_dir: &Path,
    referenced_rel_paths: &HashSet<String>,
) -> ThumbCacheStats {
    let mut stats = ThumbCacheStats::default();
    if !thumbs_dir.is_dir() {
        return stats;
    }
    for entry in WalkDir::new(thumbs_dir)
        .follow_links(false)
        .into_iter()
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
        stats.file_count += 1;
        stats.total_bytes = stats.total_bytes.saturating_add(size);

        let rel = entry
            .path()
            .strip_prefix(thumbs_dir)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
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

    let mut to_remove: Vec<(PathBuf, u64)> = Vec::new();
    for entry in WalkDir::new(thumbs_dir)
        .follow_links(false)
        .into_iter()
        .flatten()
    {
        if !entry.file_type().is_file() {
            continue;
        }
        let rel = entry
            .path()
            .strip_prefix(thumbs_dir)
            .ok()
            .map(|p| p.to_string_lossy().replace('\\', "/"))
            .unwrap_or_default();
        if !referenced_rel_paths.contains(&rel) {
            let size = entry.metadata().map(|m| m.len()).unwrap_or(0);
            to_remove.push((entry.into_path(), size));
        }
    }

    for (path, size) in to_remove {
        if std::fs::remove_file(&path).is_ok() {
            report.removed_files += 1;
            report.freed_bytes = report.freed_bytes.saturating_add(size);
        }
    }

    // Prune empty shard subdirectories (never remove thumbs_dir itself)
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

/// Rebuild WebP cover thumbnails for all existing books in `db` using `preset`
/// without dropping or reconstructing the database. Supports progress & cancellation.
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

        if !book.cover_sha1.is_empty() && rebuilt_hashes.contains(&book.cover_sha1) {
            let expected_rel = format!("{}/{}.webp", &book.cover_sha1[0..2], book.cover_sha1);
            if book.thumb_rel_path != expected_rel {
                let _ = db.update_book_thumb_info(book.id, &book.cover_sha1, &expected_rel);
            }
            report.rebuilt += 1;
            emit_rebuild_progress(progress_tx, idx + 1, &report, &file_name);
            continue;
        }

        match open_book(&path).and_then(|mut container| container.cover_payload(preset.width())) {
            Ok(payload) => {
                let cover_sha1 = match &payload {
                    PagePayload::Encoded(bytes) => sha1_hex(bytes),
                    PagePayload::Rgba { pixels, .. } => sha1_hex(pixels),
                };
                if let Some(rel) =
                    write_webp_thumbnail(&cover_sha1, payload, thumbs_dir, preset, true)
                {
                    rebuilt_hashes.insert(cover_sha1.clone());
                    if book.cover_sha1 != cover_sha1 || book.thumb_rel_path != rel {
                        let _ = db.update_book_thumb_info(book.id, &cover_sha1, &rel);
                    }
                    report.rebuilt += 1;
                } else {
                    report.failed += 1;
                    report
                        .warnings
                        .push(format!("縮圖解碼或編碼失敗: {}", path.display()));
                }
            }
            Err(e) => {
                report.failed += 1;
                report.warnings.push(format!("{}: {e}", path.display()));
            }
        }

        emit_rebuild_progress(progress_tx, idx + 1, &report, &file_name);
    }

    Ok(report)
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

/// Explicit user-triggered atomic `.zip` -> `.cbz` extension rename (never overwrites existing files).
pub fn batch_rename_zip_to_cbz(db: &Database) -> Result<RenameZipReport, CoreError> {
    let zip_books = db.list_zip_books()?;
    let mut report = RenameZipReport {
        total_candidates: zip_books.len(),
        ..Default::default()
    };

    for (book_id, old_path_str) in zip_books {
        let old_path = PathBuf::from(&old_path_str);
        if !old_path.is_file() {
            report.skipped_conflicts += 1;
            continue;
        }
        let new_path = old_path.with_extension("cbz");
        if new_path.exists() {
            report.skipped_conflicts += 1;
            continue;
        }
        match std::fs::rename(&old_path, &new_path) {
            Ok(()) => {
                let new_path_str = normalize_path_str(&new_path);
                let new_filename = new_path
                    .file_name()
                    .map(|s| s.to_string_lossy().into_owned())
                    .unwrap_or_default();
                db.rename_book_path_and_format(
                    book_id,
                    &new_path_str,
                    &new_filename,
                    BookFormat::Cbz,
                )?;
                report.renamed += 1;
            }
            Err(e) => {
                report
                    .errors
                    .push(format!("更名失敗 {}: {e}", old_path.display()));
            }
        }
    }

    Ok(report)
}

fn emit_progress(
    tx: Option<&Sender<ScanProgress>>,
    processed: usize,
    report: &ScanReport,
    path: &Path,
) {
    if let Some(sender) = tx {
        let _ = sender.try_send(ScanProgress {
            processed,
            total_discovered: report.total_discovered,
            added_or_updated: report.added_or_updated,
            skipped_unchanged: report.skipped_unchanged,
            current_file: path
                .file_name()
                .map(|s| s.to_string_lossy().into_owned())
                .unwrap_or_default(),
        });
    }
}

fn normalize_path_str(path: &Path) -> String {
    let raw = path.to_string_lossy().into_owned();
    raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_string()
}
