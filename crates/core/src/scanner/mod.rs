//! Incremental library directory scanner, WebP thumbnail generator, and
//! explicit opt-in `.zip` -> `.cbz` atomic batch renamer.

mod data_dir;
mod rename;
mod thumbs;

pub use data_dir::{
    DATA_DIR_ENV_VAR, DataDirMigrationReport, DataDirSource, ResolvedDataDir,
    clear_custom_data_dir_override, custom_data_dir_config_path, default_system_data_dir,
    load_custom_data_dir_override, migrate_data_dir_contents, paths_refer_to_same_dir,
    resolve_data_dir, resolve_data_dir_info, save_custom_data_dir_override,
    validate_target_data_dir,
};
pub use rename::{RenameZipReport, batch_rename_zip_to_cbz};
pub use thumbs::{
    CleanupThumbsReport, RebuildThumbsProgress, RebuildThumbsReport, ThumbCacheStats,
    cleanup_orphan_thumbnails, compute_thumb_cache_stats, rebuild_thumbnails, set_book_cover_page,
};

use crate::archive::folder::collect_direct_image_files;
use crate::archive::natural_sort::{is_valid_archive_image_entry, natural_cmp};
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

const UPSERT_BATCH_SIZE: usize = 50;
const MAX_SCAN_DIR_DEPTH: usize = 32;
const MAX_CACHE_INSPECT_ENTRIES: usize = 64;
const MAX_HEX_SUBDIR_PROBES: usize = 6;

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

        let Some((file_size, mtime_secs)) = read_book_stat(path, *fmt, &mut report) else {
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

/// Scan and upsert explicitly dropped files or folders (`#1` drag-and-drop import).
/// Returns `(report, first_imported_book_id)`.
pub fn scan_dropped_paths(
    db: &mut Database,
    paths: &[PathBuf],
    thumbs_dir: &Path,
    thumb_preset: ThumbQualityPreset,
    translation_dict: Option<&HashMap<(TagNamespace, String), String>>,
) -> Result<(ScanReport, Option<i64>), CoreError> {
    std::fs::create_dir_all(thumbs_dir)?;
    let mut discovered: Vec<(PathBuf, BookFormat)> = Vec::new();
    for path in paths {
        if path.is_dir() {
            discover_in_dir(path, 0, &mut discovered, None);
        } else if path.is_file()
            && let Some(fmt) = path
                .extension()
                .and_then(|e| e.to_str())
                .and_then(BookFormat::from_extension)
        {
            discovered.push((path.clone(), fmt));
        }
    }

    let mut report = ScanReport {
        total_discovered: discovered.len(),
        ..Default::default()
    };
    let mut first_id = None;
    for (path, fmt) in &discovered {
        let Some((file_size, mtime_secs)) = read_book_stat(path, *fmt, &mut report) else {
            continue;
        };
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
                let id = db.upsert_book(&rec)?;
                if first_id.is_none() {
                    first_id = Some(id);
                }
                report.added_or_updated += 1;
            }
            Err(ArchiveError::PdfiumNotAvailable { .. }) => {
                report
                    .warnings
                    .push(format!("略過 PDF（缺少 pdfium.dll）: {}", path.display()));
            }
            Err(e) => report.warnings.push(format!("{}: {e}", path.display())),
        }
    }
    Ok((report, first_id))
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
        discover_in_dir(root, 0, &mut discovered, cancel);
    }
    (discovered, valid_roots)
}

/// Recursively discover archive files and loose image-folder books (`BookFormat::Dir`).
/// If a directory directly contains supported image files, it is treated as a single folder book
/// and is not descended further for nested books.
fn discover_in_dir(
    dir: &Path,
    depth: usize,
    out: &mut Vec<(PathBuf, BookFormat)>,
    cancel: Option<&Arc<AtomicBool>>,
) {
    if depth > MAX_SCAN_DIR_DEPTH || is_cancelled(cancel) || is_thumbnail_cache_dir(dir) {
        return;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return;
    };

    let mut has_direct_images = false;
    let mut archives: Vec<(PathBuf, BookFormat)> = Vec::new();
    let mut subdirs: Vec<PathBuf> = Vec::new();

    for entry in entries.flatten() {
        if is_cancelled(cancel) {
            return;
        }
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if ft.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if name.starts_with('.') || name.eq_ignore_ascii_case("__MACOSX") {
            continue;
        }

        let path = entry.path();
        if ft.is_file() {
            if is_valid_archive_image_entry(&name) {
                has_direct_images = true;
            } else if let Some(fmt) = path
                .extension()
                .and_then(|e| e.to_str())
                .and_then(BookFormat::from_extension)
            {
                archives.push((path, fmt));
            }
        } else if ft.is_dir() {
            subdirs.push(path);
        }
    }

    if has_direct_images {
        out.push((dir.to_path_buf(), BookFormat::Dir));
        return;
    }

    archives.sort_by(|(a, _), (b, _)| natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));
    subdirs.sort_by(|a, b| natural_cmp(&a.to_string_lossy(), &b.to_string_lossy()));

    out.extend(archives);
    for sub in subdirs {
        discover_in_dir(&sub, depth + 1, out, cancel);
    }
}

/// Returns `true` when `dir` is a recognizable thumbnail cache folder (such as `.thumbnails`,
/// LANraragi-style `thumb/00..ff/<40-hex-sha1>.jpg`, or flat `thumbs/<sha1>.webp`) while never
/// falsely skipping real manga directories that happen to be named `thumb`.
fn is_thumbnail_cache_dir(dir: &Path) -> bool {
    let Some(name) = dir.file_name().and_then(|n| n.to_str()) else {
        return false;
    };
    if name.eq_ignore_ascii_case(".thumbnails") {
        return true;
    }
    let is_thumb_name = name.eq_ignore_ascii_case("thumb")
        || name.eq_ignore_ascii_case("thumbs")
        || name.eq_ignore_ascii_case("thumbnail")
        || name.eq_ignore_ascii_case("thumbnails");
    if !is_thumb_name {
        return false;
    }
    let Ok(entries) = std::fs::read_dir(dir) else {
        return false;
    };

    let mut hex2_subdirs: Vec<PathBuf> = Vec::new();
    let mut hash_images = 0usize;

    for entry in entries.flatten().take(MAX_CACHE_INSPECT_ENTRIES) {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let entry_name = entry.file_name().to_string_lossy().into_owned();
        if is_ignorable_cache_entry(&entry_name) {
            continue;
        }
        if ft.is_dir() {
            if !is_two_char_hex(&entry_name) {
                return false;
            }
            if hex2_subdirs.len() < MAX_HEX_SUBDIR_PROBES {
                hex2_subdirs.push(entry.path());
            }
            continue;
        }
        if ft.is_file() {
            if is_hex_hash_image_name(&entry_name) {
                hash_images += 1;
                continue;
            }
            return false;
        }
    }

    if !hex2_subdirs.is_empty() {
        return verify_hex_shard_subdirs(&hex2_subdirs);
    }
    hash_images > 0
}

fn verify_hex_shard_subdirs(subdirs: &[PathBuf]) -> bool {
    let mut verified_hash_dir = false;
    for sub in subdirs {
        match inspect_hex_shard_dir(sub) {
            ShardDirKind::HashImagesOnly => verified_hash_dir = true,
            ShardDirKind::Empty => {}
            ShardDirKind::RegularContent => return false,
        }
    }
    verified_hash_dir
}

enum ShardDirKind {
    HashImagesOnly,
    Empty,
    RegularContent,
}

fn inspect_hex_shard_dir(dir: &Path) -> ShardDirKind {
    let Ok(entries) = std::fs::read_dir(dir) else {
        return ShardDirKind::RegularContent;
    };
    let mut hash_images = 0usize;
    for entry in entries.flatten().take(MAX_CACHE_INSPECT_ENTRIES) {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        let name = entry.file_name().to_string_lossy().into_owned();
        if is_ignorable_cache_entry(&name) {
            continue;
        }
        if ft.is_file() && is_hex_hash_image_name(&name) {
            hash_images += 1;
        } else {
            return ShardDirKind::RegularContent;
        }
    }
    if hash_images > 0 {
        ShardDirKind::HashImagesOnly
    } else {
        ShardDirKind::Empty
    }
}

fn is_ignorable_cache_entry(name: &str) -> bool {
    name.starts_with('.')
        || name.eq_ignore_ascii_case("thumbs.db")
        || name.eq_ignore_ascii_case("desktop.ini")
}

fn is_two_char_hex(name: &str) -> bool {
    name.len() == 2 && name.bytes().all(|b| b.is_ascii_hexdigit())
}

fn is_hex_hash_image_name(name: &str) -> bool {
    if !is_valid_archive_image_entry(name) {
        return false;
    }
    let Some(stem) = Path::new(name).file_stem().and_then(|s| s.to_str()) else {
        return false;
    };
    matches!(stem.len(), 32 | 40 | 64) && stem.bytes().all(|b| b.is_ascii_hexdigit())
}

fn read_book_stat(path: &Path, fmt: BookFormat, report: &mut ScanReport) -> Option<(u64, i64)> {
    if fmt != BookFormat::Dir {
        return read_file_stat(path, report);
    }
    let dir_mtime = std::fs::metadata(path)
        .ok()
        .and_then(|m| m.modified().ok())
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_secs() as i64)
        .unwrap_or(0);
    let images = match collect_direct_image_files(path) {
        Ok(list) => list,
        Err(e) => {
            report.warnings.push(format!("{}: {e}", path.display()));
            return None;
        }
    };
    let mut total_size: u64 = 0;
    let mut max_mtime = dir_mtime;
    for img_path in images {
        if let Ok(meta) = std::fs::metadata(&img_path) {
            total_size = total_size.saturating_add(meta.len());
            let mtime = meta
                .modified()
                .ok()
                .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
                .map(|d| d.as_secs() as i64)
                .unwrap_or(0);
            if mtime > max_mtime {
                max_mtime = mtime;
            }
        }
    }
    Some((total_size, max_mtime))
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
    let root_keys: Vec<(String, String)> = valid_roots
        .iter()
        .map(|r| {
            let exact = path_compare_key(&normalize_path_str(r));
            let mut prefix = exact.clone();
            if !prefix.ends_with('\\') && !prefix.ends_with('/') {
                prefix.push(std::path::MAIN_SEPARATOR);
            }
            (exact, prefix)
        })
        .collect();

    let missing_ids: Vec<i64> = fingerprints
        .iter()
        .filter(|(p, _)| {
            let key = path_compare_key(p);
            let under_root = root_keys
                .iter()
                .any(|(exact, pref)| key == *exact || key.starts_with(pref));
            under_root && !seen_keys.contains(&key)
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
