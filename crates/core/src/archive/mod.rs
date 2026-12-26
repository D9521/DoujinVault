//! Unified multi-format book container abstraction (`.cbz`/`.zip`, `.cbr`/`.rar`, `.epub`, `.pdf`).

pub mod cbr_rar;
pub mod cbz_zip;
pub mod epub;
pub mod natural_sort;
pub mod pdf;

use crate::error::ArchiveError;
use crate::model::BookFormat;
use sha1::{Digest, Sha1};
use std::io::Read;
use std::path::Path;

pub(crate) const MAX_ARCHIVE_PAGE_BYTES: usize = 64 * 1024 * 1024;
const MAX_PREALLOC_BYTES: usize = 4 * 1024 * 1024;

#[derive(Debug, Clone)]
pub enum PagePayload {
    /// Raw compressed image bytes (`jpeg`, `png`, or `webp`).
    Encoded(Vec<u8>),
    /// Already rasterized RGBA8888 pixels (used by PDFium direct rendering).
    Rgba {
        width: u32,
        height: u32,
        pixels: Vec<u8>,
    },
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct EmbeddedMeta {
    pub title: Option<String>,
    pub creators: Vec<String>,
    pub language: Option<String>,
    pub subjects: Vec<String>,
}

pub trait BookContainer: Send {
    fn format(&self) -> BookFormat;
    fn page_count(&self) -> usize;
    fn cover_payload(&mut self, target_width: u32) -> Result<PagePayload, ArchiveError>;
    fn load_page(
        &mut self,
        index: usize,
        target_width: u32,
        target_height: u32,
    ) -> Result<PagePayload, ArchiveError>;
    fn embedded_metadata(&self) -> Option<EmbeddedMeta> {
        None
    }
}

/// Open any supported archive/document format via unified `BookContainer` trait.
pub fn open_book(path: &Path) -> Result<Box<dyn BookContainer>, ArchiveError> {
    let format = BookFormat::from_path(path)
        .ok_or_else(|| ArchiveError::UnsupportedFormat(path.display().to_string()))?;

    match format {
        BookFormat::Cbz | BookFormat::Zip => Ok(Box::new(cbz_zip::CbzZipContainer::open(path)?)),
        BookFormat::Cbr | BookFormat::Rar => Ok(Box::new(cbr_rar::CbrRarContainer::open(path)?)),
        BookFormat::Epub => Ok(Box::new(epub::EpubContainer::open(path)?)),
        BookFormat::Pdf => Ok(Box::new(pdf::PdfContainer::open(path)?)),
    }
}

/// Compute lowercase hex SHA-1 digest of raw cover bytes.
pub fn sha1_hex(bytes: &[u8]) -> String {
    let digest = Sha1::digest(bytes);
    let mut out = String::with_capacity(40);
    for b in digest {
        use std::fmt::Write as _;
        let _ = write!(&mut out, "{b:02x}");
    }
    out
}

/// Map `zip` open/decryption errors consistently across CBZ and EPUB containers.
pub(crate) fn map_zip_open_error(err: zip::result::ZipError) -> ArchiveError {
    match err {
        zip::result::ZipError::UnsupportedArchive(msg)
            if msg.to_ascii_lowercase().contains("password")
                || msg.to_ascii_lowercase().contains("encrypt") =>
        {
            ArchiveError::EncryptedArchive(msg.to_string())
        }
        other => ArchiveError::CorruptArchive(other.to_string()),
    }
}

/// Read a ZIP entry into memory with a hard upper bound to block decompression bombs.
pub(crate) fn read_zip_entry_capped<R: Read>(
    entry: R,
    max_bytes: usize,
    size_hint: u64,
    label: &str,
) -> Result<Vec<u8>, ArchiveError> {
    let initial_cap = usize::try_from(size_hint)
        .unwrap_or(0)
        .min(max_bytes)
        .min(MAX_PREALLOC_BYTES);
    let mut buf = Vec::with_capacity(initial_cap);
    let limit = u64::try_from(max_bytes)
        .unwrap_or(u64::MAX)
        .saturating_add(1);
    entry.take(limit).read_to_end(&mut buf)?;
    if buf.len() > max_bytes {
        return Err(ArchiveError::CorruptArchive(format!(
            "{label} 解壓後超過上限 ({} MiB)",
            max_bytes / (1024 * 1024)
        )));
    }
    Ok(buf)
}
