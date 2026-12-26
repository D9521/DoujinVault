//! Incremental library directory scanner, WebP thumbnail generator, and
//! explicit opt-in `.zip` -> `.cbz` atomic batch renamer.

mod rename;
mod thumbs;

pub use rename::{RenameZipReport, batch_rename_zip_to_cbz};
pub use thumbs::{
    CleanupThumbsReport, RebuildThumbsProgress, RebuildThumbsReport, ThumbCacheStats,
    cleanup_orphan_thumbnails, compute_thumb_cache_stats, rebuild_thumbnails,
};

use crate::archive::open_book;
use crate::db::{Database, FileFingerprint, NewBookRecord};
use crate::error::{ArchiveError, CoreError};
use crate::metadata::apply_translation_dict;
use crate::metadata::filename_parser::{fuse_with_embedded_meta, parse_doujin_filename};
use crate::model::{BookFormat, MetadataStatus, TagNamespace, ThumbQualityPreset};
use crossbeam_channel::Sender;
use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::UNIX_EPOCH;
use thumbs::{compute_cover_sha1, write_webp_thumbnail};
use walkdir::WalkDir;

const UPSERT_BATCH_SIZE: usize = 50;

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
    let fp_by_key = index_fingerprints_by_compare_key(&fingerprints);

    let (discovered, valid_roots) = discover_candidate_files(roots, cancel);
    let mut report = ScanReport {
        total_discovered: discovered.len(),
        ..Default::default()
    };

    let mut seen_keys: HashSet<String> = HashSet::with_capacity(discovered.len());
    let mut pending_batch: Vec<NewBookRecord> = Vec::with_capacity(UPSERT_BATCH_SIZE);

    for (idx, (path, fmt)) in discovered.iter().enumerate() {
        if is_cancelled(cancel) {
            break;
        }

        let path_str = normalize_path_str(path);
        let cmp_key = path_compare_key(&path_str);
        seen_keys.insert(cmp_key.clone());

        let Some((file_size, mtime_secs)) = read_file_stat(path, &mut report) else {
            continue;
        };

        if let Some((stored_path, fp)) = fp_by_key.get(&cmp_key)
            && fp.mtime_secs == mtime_secs
            && fp.file_size == file_size
        {
            if *stored_path != path_str {
                let _ = db.update_book_file_path(fp.id, &path_str);
            }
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
                pending_batch.push(rec);
                if pending_batch.len() >= UPSERT_BATCH_SIZE {
                    report.added_or_updated += db.upsert_books_batch(&pending_batch)?;
                    pending_batch.clear();
                }
            }
            Err(ArchiveError::PdfiumNotAvailable { .. }) => {
                report
                    .warnings
                    .push(format!("略過 PDF（缺少 pdfium.dll）: {}", path.display()));
            }
            Err(e) => {
                report.warnings.push(format!("{}: {e}", path.display()));
            }
        }

        emit_progress(progress_tx, idx + 1, &report, path);
    }

    if !pending_batch.is_empty() {
        report.added_or_updated += db.upsert_books_batch(&pending_batch)?;
    }

    if !is_cancelled(cancel) && !valid_roots.is_empty() {
        report.removed_missing = prune_missing_books(db, &valid_roots, &fingerprints, &seen_keys)?;
    }

    Ok(report)
}

fn discover_candidate_files(
    roots: &[PathBuf],
    cancel: Option<&Arc<AtomicBool>>,
) -> (Vec<(PathBuf, BookFormat)>, Vec<PathBuf>) {
    let mut discovered = Vec::new();
    let mut valid_roots = Vec::new();
    for root in roots {
        if is_cancelled(cancel) {
            break;
        }
        if !root.is_dir() {
            continue;
        }
        valid_roots.push(root.clone());
        for entry in WalkDir::new(root).follow_links(false).into_iter().flatten() {
            if is_cancelled(cancel) {
                break;
            }
            if !entry.file_type().is_file() {
                continue;
            }
            if let Some(fmt) = BookFormat::from_path(entry.path()) {
                discovered.push((entry.into_path(), fmt));
            }
        }
    }
    (discovered, valid_roots)
}

fn read_file_stat(path: &Path, report: &mut ScanReport) -> Option<(u64, i64)> {
    let meta = match std::fs::metadata(path) {
        Ok(m) => m,
        Err(e) => {
            report.warnings.push(format!("{}: {e}", path.display()));
            return None;
        }
    };
    let file_size = meta.len();
    let mtime_secs = meta
        .modified()
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    Some((file_size, mtime_secs))
}

fn prune_missing_books(
    db: &mut Database,
    valid_roots: &[PathBuf],
    fingerprints: &HashMap<String, FileFingerprint>,
    seen_keys: &HashSet<String>,
) -> Result<usize, CoreError> {
    let root_prefixes: Vec<String> = valid_roots
        .iter()
        .map(|r| {
            let mut s = path_compare_key(&normalize_path_str(r));
            if !s.ends_with('\\') && !s.ends_with('/') {
                s.push(std::path::MAIN_SEPARATOR);
            }
            s
        })
        .collect();

    let missing_ids: Vec<i64> = fingerprints
        .iter()
        .filter(|(p, _)| {
            let key = path_compare_key(p);
            root_prefixes.iter().any(|pref| key.starts_with(pref)) && !seen_keys.contains(&key)
        })
        .map(|(_, fp)| fp.id)
        .collect();

    if missing_ids.is_empty() {
        return Ok(0);
    }
    Ok(db.delete_books_by_ids(&missing_ids)?)
}

fn index_fingerprints_by_compare_key(
    fingerprints: &HashMap<String, FileFingerprint>,
) -> HashMap<String, (&str, &FileFingerprint)> {
    fingerprints
        .iter()
        .map(|(p, fp)| (path_compare_key(p), (p.as_str(), fp)))
        .collect()
}

fn path_compare_key(path: &str) -> String {
    if cfg!(windows) {
        path.replace('/', "\\").to_ascii_lowercase()
    } else {
        path.to_string()
    }
}

fn is_cancelled(cancel: Option<&Arc<AtomicBool>>) -> bool {
    cancel.is_some_and(|c| c.load(Ordering::Acquire))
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

    let cover_sha1 = compute_cover_sha1(&cover_payload);
    let thumb_rel_path =
        write_webp_thumbnail(&cover_sha1, cover_payload, thumbs_dir, thumb_preset, false)
            .unwrap_or_default();

    let raw_filename = path
        .file_name()
        .map(|s| s.to_string_lossy().into_owned())
        .unwrap_or_default();
    let mut parsed =
        fuse_with_embedded_meta(parse_doujin_filename(&raw_filename), embedded.as_ref());

    if let Some(dict) = translation_dict {
        apply_translation_dict(&mut parsed.tags, dict);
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

pub(super) fn normalize_path_str(path: &Path) -> String {
    let raw = path.to_string_lossy().into_owned();
    raw.strip_prefix(r"\\?\").unwrap_or(&raw).to_string()
}
