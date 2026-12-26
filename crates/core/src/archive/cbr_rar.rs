//! Native `.cbr` / `.rar` container via `unrar` (RAR4 + RAR5, zero external CLI).
//!
//! For non-solid RAR archives, pages are streamed directly from the target entry.
//! For solid RAR archives, a bounded per-book sliding buffer (max 64 MB) caches
//! raw compressed image bytes (`jpg`/`png`/`webp`, NOT decoded RGBA) around the
//! active reading window so turning pages does not re-decompress from entry 0.

use crate::archive::natural_sort::{is_valid_archive_image_entry, natural_cmp};
use crate::archive::{BookContainer, MAX_ARCHIVE_PAGE_BYTES, PagePayload};
use crate::error::ArchiveError;
use crate::model::BookFormat;
use std::collections::{HashMap, VecDeque};
use std::path::{Path, PathBuf};
use unrar::Archive;

#[cfg(target_os = "windows")]
#[link(name = "advapi32")]
unsafe extern "system" {}

const SOLID_BUFFER_LIMIT_BYTES: usize = MAX_ARCHIVE_PAGE_BYTES;
const SOLID_WINDOW_AHEAD: usize = 24;
const SOLID_WINDOW_BEHIND: usize = 2;

struct SolidPageBuffer {
    max_bytes: usize,
    current_bytes: usize,
    entries: HashMap<usize, Vec<u8>>,
    order: VecDeque<usize>,
}

impl SolidPageBuffer {
    fn new(max_bytes: usize) -> Self {
        Self {
            max_bytes,
            current_bytes: 0,
            entries: HashMap::new(),
            order: VecDeque::new(),
        }
    }

    fn get(&self, page_index: usize) -> Option<&[u8]> {
        self.entries.get(&page_index).map(Vec::as_slice)
    }

    fn insert(&mut self, page_index: usize, data: Vec<u8>) {
        if data.len() > self.max_bytes {
            return;
        }
        if let Some(prev) = self.entries.remove(&page_index) {
            self.current_bytes = self.current_bytes.saturating_sub(prev.len());
            self.order.retain(|&idx| idx != page_index);
        }
        while self.current_bytes.saturating_add(data.len()) > self.max_bytes {
            let Some(oldest) = self.order.pop_front() else {
                break;
            };
            if let Some(evicted) = self.entries.remove(&oldest) {
                self.current_bytes = self.current_bytes.saturating_sub(evicted.len());
            }
        }
        self.current_bytes = self.current_bytes.saturating_add(data.len());
        self.entries.insert(page_index, data);
        self.order.push_back(page_index);
    }
}

pub struct CbrRarContainer {
    path: PathBuf,
    format: BookFormat,
    is_solid: bool,
    /// Naturally sorted internal entry names as reported by unrar.
    page_names: Vec<PathBuf>,
    /// Lookup from normalized entry path -> page index for single-pass solid streaming.
    name_to_page: HashMap<PathBuf, usize>,
    solid_buf: Option<SolidPageBuffer>,
}

impl CbrRarContainer {
    pub fn open(path: &Path) -> Result<Self, ArchiveError> {
        let format = match BookFormat::from_path(path) {
            Some(BookFormat::Rar) => BookFormat::Rar,
            _ => BookFormat::Cbr,
        };

        let (is_solid, mut entries) = collect_rar_image_entries(path)?;
        if entries.is_empty() {
            return Err(ArchiveError::EmptyBook(path.display().to_string()));
        }

        entries.sort_by(|(a, _), (b, _)| natural_cmp(a, b));
        let page_names: Vec<PathBuf> = entries.into_iter().map(|(_, p)| p).collect();
        let name_to_page: HashMap<PathBuf, usize> = page_names
            .iter()
            .enumerate()
            .map(|(idx, p)| (p.clone(), idx))
            .collect();

        Ok(Self {
            path: path.to_path_buf(),
            format,
            is_solid,
            page_names,
            name_to_page,
            solid_buf: is_solid.then(|| SolidPageBuffer::new(SOLID_BUFFER_LIMIT_BYTES)),
        })
    }

    pub fn is_solid(&self) -> bool {
        self.is_solid
    }

    fn read_non_solid(&self, target: &Path) -> Result<Vec<u8>, ArchiveError> {
        let mut open = Archive::new(&self.path)
            .open_for_processing()
            .map_err(|e| ArchiveError::CorruptArchive(e.to_string()))?;

        while let Some(header) = open
            .read_header()
            .map_err(|e| ArchiveError::CorruptArchive(e.to_string()))?
        {
            if header.entry().filename == target {
                check_rar_entry_size(header.entry().unpacked_size, target)?;
                let (bytes, _next) = header
                    .read()
                    .map_err(|e| ArchiveError::CorruptArchive(e.to_string()))?;
                return Ok(bytes);
            }
            open = header
                .skip()
                .map_err(|e| ArchiveError::CorruptArchive(e.to_string()))?;
        }

        Err(ArchiveError::CorruptArchive(format!(
            "RAR 條目不存在: {}",
            target.display()
        )))
    }

    fn read_solid_window(&mut self, index: usize) -> Result<Vec<u8>, ArchiveError> {
        if let Some(buf) = &self.solid_buf
            && let Some(cached) = buf.get(index)
        {
            return Ok(cached.to_vec());
        }

        let win_start = index.saturating_sub(SOLID_WINDOW_BEHIND);
        let win_end = (index + SOLID_WINDOW_AHEAD).min(self.page_names.len());
        let mut open = Archive::new(&self.path)
            .open_for_processing()
            .map_err(|e| ArchiveError::CorruptArchive(e.to_string()))?;

        let mut target_bytes: Option<Vec<u8>> = None;
        let mut collected_in_window = 0usize;
        let expected_in_window = win_end.saturating_sub(win_start);

        while let Some(header) = open
            .read_header()
            .map_err(|e| ArchiveError::CorruptArchive(e.to_string()))?
        {
            let maybe_page_idx = self.name_to_page.get(&header.entry().filename).copied();
            if let Some(page_idx) = maybe_page_idx
                && (page_idx == index || (page_idx >= win_start && page_idx < win_end))
            {
                check_rar_entry_size(header.entry().unpacked_size, &header.entry().filename)?;
                let (bytes, next) = header
                    .read()
                    .map_err(|e| ArchiveError::CorruptArchive(e.to_string()))?;
                if page_idx == index {
                    target_bytes = Some(bytes.clone());
                }
                if let Some(buf) = &mut self.solid_buf {
                    buf.insert(page_idx, bytes);
                }
                collected_in_window += 1;
                open = next;
                if target_bytes.is_some() && collected_in_window >= expected_in_window {
                    break;
                }
                continue;
            }
            open = header
                .skip()
                .map_err(|e| ArchiveError::CorruptArchive(e.to_string()))?;
        }

        target_bytes.ok_or_else(|| {
            ArchiveError::CorruptArchive(format!("無法從固實 RAR 讀取第 {index} 頁"))
        })
    }
}

impl BookContainer for CbrRarContainer {
    fn format(&self) -> BookFormat {
        self.format
    }

    fn page_count(&self) -> usize {
        self.page_names.len()
    }

    fn cover_payload(&mut self, _target_width: u32) -> Result<PagePayload, ArchiveError> {
        self.load_page(0, 0, 0)
    }

    fn load_page(
        &mut self,
        index: usize,
        _target_width: u32,
        _target_height: u32,
    ) -> Result<PagePayload, ArchiveError> {
        let count = self.page_names.len();
        if index >= count {
            return Err(ArchiveError::PageOutOfBounds { index, count });
        }

        if self.is_solid {
            self.read_solid_window(index).map(PagePayload::Encoded)
        } else {
            let target = self
                .page_names
                .get(index)
                .ok_or(ArchiveError::PageOutOfBounds { index, count })?
                .clone();
            self.read_non_solid(&target).map(PagePayload::Encoded)
        }
    }
}

fn check_rar_entry_size(unpacked_size: u64, filename: &Path) -> Result<(), ArchiveError> {
    if unpacked_size > MAX_ARCHIVE_PAGE_BYTES as u64 {
        return Err(ArchiveError::CorruptArchive(format!(
            "RAR 頁面過大（超過 {} MiB）: {}",
            MAX_ARCHIVE_PAGE_BYTES / (1024 * 1024),
            filename.display()
        )));
    }
    Ok(())
}

fn collect_rar_image_entries(
    archive_path: &Path,
) -> Result<(bool, Vec<(String, PathBuf)>), ArchiveError> {
    let mut open = Archive::new(archive_path).open_for_listing().map_err(|e| {
        let msg = e.to_string();
        if msg.to_ascii_lowercase().contains("password")
            || msg.to_ascii_lowercase().contains("encrypt")
        {
            ArchiveError::EncryptedArchive(archive_path.display().to_string())
        } else {
            ArchiveError::CorruptArchive(format!("{}: {msg}", archive_path.display()))
        }
    })?;
    if open.has_encrypted_headers() {
        return Err(ArchiveError::EncryptedArchive(
            archive_path.display().to_string(),
        ));
    }

    let is_solid = open.is_solid();
    let mut entries = Vec::new();
    while let Some(header) = open
        .read_header()
        .map_err(|e| ArchiveError::CorruptArchive(e.to_string()))?
    {
        if let Some(item) = inspect_rar_image_entry(header.entry(), archive_path)? {
            entries.push(item);
        }
        open = header
            .skip()
            .map_err(|e| ArchiveError::CorruptArchive(e.to_string()))?;
    }
    Ok((is_solid, entries))
}

fn inspect_rar_image_entry(
    entry: &unrar::FileHeader,
    archive_path: &Path,
) -> Result<Option<(String, PathBuf)>, ArchiveError> {
    if !entry.is_file() {
        return Ok(None);
    }
    let raw_path = entry.filename.clone();
    let display = raw_path.to_string_lossy().into_owned();
    if !is_valid_archive_image_entry(&display) {
        return Ok(None);
    }
    if entry.is_encrypted() {
        return Err(ArchiveError::EncryptedArchive(
            archive_path.display().to_string(),
        ));
    }
    Ok(Some((display, raw_path)))
}
