//! Unified multi-format book container abstraction (`.cbz`/`.zip`, `.cbr`/`.rar`, `.epub`, `.pdf`).

pub mod cbr_rar;
pub mod cbz_zip;
pub mod epub;
pub mod natural_sort;
pub mod pdf;

use crate::error::ArchiveError;
use crate::model::BookFormat;
use sha1::{Digest, Sha1};
use std::path::Path;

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
