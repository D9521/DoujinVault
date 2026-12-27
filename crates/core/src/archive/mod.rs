//! Unified multi-format book container abstraction (`.cbz`/`.zip`, `.cbr`/`.rar`, `.epub`, `.pdf`, image folder).

pub mod cbr_rar;
pub mod cbz_zip;
pub mod epub;
pub mod folder;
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

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum ArchiveMagic {
    Zip,
    Rar,
    Pdf,
}

fn detect_archive_magic(path: &Path) -> Option<ArchiveMagic> {
    let mut file = std::fs::File::open(path).ok()?;
    let mut header = [0u8; 8];
    let n = file.read(&mut header).ok()?;
    if (n >= 8 && &header[..8] == b"Rar!\x1A\x07\x01\x00")
        || (n >= 7 && &header[..7] == b"Rar!\x1A\x07\x00")
    {
        return Some(ArchiveMagic::Rar);
    }
    if n >= 4
        && (&header[..4] == b"PK\x03\x04"
            || &header[..4] == b"PK\x05\x06"
            || &header[..4] == b"PK\x07\x08")
    {
        return Some(ArchiveMagic::Zip);
    }
    if n >= 5 && &header[..5] == b"%PDF-" {
        return Some(ArchiveMagic::Pdf);
    }
    None
}

/// Open any supported archive/document format via unified `BookContainer` trait.
///
/// Inspects container magic bytes for regular files so mislabeled archives
/// (such as RAR4/RAR5 archives saved with a `.cbz` extension or ZIP archives
/// saved with a `.cbr` extension) open transparently.
pub fn open_book(path: &Path) -> Result<Box<dyn BookContainer>, ArchiveError> {
    let format = BookFormat::from_path(path)
        .ok_or_else(|| ArchiveError::UnsupportedFormat(path.display().to_string()))?;

    if format == BookFormat::Dir {
        return Ok(Box::new(folder::FolderContainer::open(path)?));
    }

    match detect_archive_magic(path) {
        Some(ArchiveMagic::Rar) => Ok(Box::new(cbr_rar::CbrRarContainer::open(path)?)),
        Some(ArchiveMagic::Pdf) => Ok(Box::new(pdf::PdfContainer::open(path)?)),
        Some(ArchiveMagic::Zip) => match format {
            BookFormat::Epub => Ok(Box::new(epub::EpubContainer::open(path)?)),
            _ => Ok(Box::new(cbz_zip::CbzZipContainer::open(path)?)),
        },
        None => match format {
            BookFormat::Cbz | BookFormat::Zip => {
                Ok(Box::new(cbz_zip::CbzZipContainer::open(path)?))
            }
            BookFormat::Cbr | BookFormat::Rar => {
                Ok(Box::new(cbr_rar::CbrRarContainer::open(path)?))
            }
            BookFormat::Epub => Ok(Box::new(epub::EpubContainer::open(path)?)),
            BookFormat::Pdf => Ok(Box::new(pdf::PdfContainer::open(path)?)),
            BookFormat::Dir => Ok(Box::new(folder::FolderContainer::open(path)?)),
        },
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

/// Detect standard image file extension & MIME type from raw encoded image magic bytes.
pub fn sniff_image_format(bytes: &[u8]) -> (&'static str, &'static str) {
    if bytes.starts_with(&[0x89, 0x50, 0x4E, 0x47]) {
        ("png", "image/png")
    } else if bytes.starts_with(&[0xFF, 0xD8, 0xFF]) {
        ("jpg", "image/jpeg")
    } else if bytes.len() >= 12 && &bytes[0..4] == b"RIFF" && &bytes[8..12] == b"WEBP" {
        ("webp", "image/webp")
    } else if bytes.starts_with(b"GIF8") {
        ("gif", "image/gif")
    } else if bytes.starts_with(b"BM") {
        ("bmp", "image/bmp")
    } else {
        ("png", "image/png")
    }
}

/// Extract a single page as encoded image bytes (`(bytes, ext, mime)`) for export or HTTP streaming (`#16`, `#18`).
pub fn extract_page_encoded(
    book_path: &Path,
    page_index: usize,
) -> Result<(Vec<u8>, &'static str, &'static str), ArchiveError> {
    let mut container = open_book(book_path)?;
    let payload = container.load_page(page_index, 1800, 0)?;
    match payload {
        PagePayload::Encoded(bytes) => {
            let (ext, mime) = sniff_image_format(&bytes);
            Ok((bytes, ext, mime))
        }
        PagePayload::Rgba {
            width,
            height,
            pixels,
        } => {
            let Some(img) = image::RgbaImage::from_raw(width, height, pixels) else {
                return Err(ArchiveError::CorruptArchive(
                    "無效的 RGBA 頁面像素".to_string(),
                ));
            };
            let mut out = std::io::Cursor::new(Vec::new());
            image::DynamicImage::ImageRgba8(img)
                .write_to(&mut out, image::ImageFormat::Png)
                .map_err(|e| ArchiveError::CorruptArchive(format!("PNG 編碼失敗: {e}")))?;
            Ok((out.into_inner(), "png", "image/png"))
        }
    }
}
