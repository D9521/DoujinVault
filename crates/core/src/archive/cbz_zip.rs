//! Streaming `.cbz` / `.zip` container (zero temporary disk extraction).

use crate::archive::natural_sort::{is_valid_archive_image_entry, natural_cmp};
use crate::archive::{
    BookContainer, MAX_ARCHIVE_PAGE_BYTES, PagePayload, map_zip_open_error, read_zip_entry_capped,
};
use crate::error::ArchiveError;
use crate::model::BookFormat;
use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use zip::ZipArchive;

pub struct CbzZipContainer {
    format: BookFormat,
    archive: ZipArchive<BufReader<File>>,
    page_indices: Vec<usize>,
}

impl CbzZipContainer {
    pub fn open(path: &Path) -> Result<Self, ArchiveError> {
        let format = match BookFormat::from_path(path) {
            Some(BookFormat::Zip) => BookFormat::Zip,
            _ => BookFormat::Cbz,
        };

        let file = File::open(path)?;
        let mut archive = ZipArchive::new(BufReader::new(file))
            .map_err(|e| ArchiveError::CorruptArchive(e.to_string()))?;

        let mut entries: Vec<(String, usize)> = Vec::new();
        for idx in 0..archive.len() {
            let entry_name = match archive.by_index_raw(idx) {
                Ok(entry) => {
                    if entry.is_dir() {
                        continue;
                    }
                    entry
                        .name()
                        .map_err(|e| ArchiveError::CorruptArchive(e.to_string()))?
                        .into_owned()
                }
                Err(e) => {
                    return Err(ArchiveError::CorruptArchive(e.to_string()));
                }
            };
            if is_valid_archive_image_entry(&entry_name) {
                entries.push((entry_name, idx));
            }
        }

        if entries.is_empty() {
            return Err(ArchiveError::EmptyBook(path.display().to_string()));
        }

        entries.sort_by(|(a, _), (b, _)| natural_cmp(a, b));
        let page_indices = entries.into_iter().map(|(_, idx)| idx).collect();

        Ok(Self {
            format,
            archive,
            page_indices,
        })
    }

    fn read_entry_bytes(&mut self, index: usize) -> Result<Vec<u8>, ArchiveError> {
        let count = self.page_indices.len();
        let entry_idx = *self
            .page_indices
            .get(index)
            .ok_or(ArchiveError::PageOutOfBounds { index, count })?;

        let entry = self
            .archive
            .by_index(entry_idx)
            .map_err(map_zip_open_error)?;
        let size_hint = entry.size();
        read_zip_entry_capped(entry, MAX_ARCHIVE_PAGE_BYTES, size_hint, "ZIP 頁面")
    }
}

impl BookContainer for CbzZipContainer {
    fn format(&self) -> BookFormat {
        self.format
    }

    fn page_count(&self) -> usize {
        self.page_indices.len()
    }

    fn cover_payload(&mut self, _target_width: u32) -> Result<PagePayload, ArchiveError> {
        self.read_entry_bytes(0).map(PagePayload::Encoded)
    }

    fn load_page(
        &mut self,
        index: usize,
        _target_width: u32,
        _target_height: u32,
    ) -> Result<PagePayload, ArchiveError> {
        self.read_entry_bytes(index).map(PagePayload::Encoded)
    }
}
