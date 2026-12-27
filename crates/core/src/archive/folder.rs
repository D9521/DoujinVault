//! Loose image folder container (`BookFormat::Dir`) for extracted manga/doujinshi directories.

use super::natural_sort::{is_valid_archive_image_entry, natural_cmp};
use super::{BookContainer, MAX_ARCHIVE_PAGE_BYTES, PagePayload, read_zip_entry_capped};
use crate::error::ArchiveError;
use crate::model::BookFormat;
use std::fs::File;
use std::path::{Path, PathBuf};

/// Read-only book container backed by a directory containing loose image files.
pub struct FolderContainer {
    pages: Vec<PathBuf>,
}

impl FolderContainer {
    pub fn open(dir_path: &Path) -> Result<Self, ArchiveError> {
        if !dir_path.is_dir() {
            return Err(ArchiveError::CorruptArchive(format!(
                "不是有效的圖片資料夾: {}",
                dir_path.display()
            )));
        }

        let pages = collect_direct_image_files(dir_path)?;
        if pages.is_empty() {
            return Err(ArchiveError::EmptyBook(dir_path.display().to_string()));
        }

        Ok(Self { pages })
    }
}

impl BookContainer for FolderContainer {
    fn format(&self) -> BookFormat {
        BookFormat::Dir
    }

    fn page_count(&self) -> usize {
        self.pages.len()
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
        let Some(page_path) = self.pages.get(index) else {
            return Err(ArchiveError::PageOutOfBounds {
                index,
                count: self.pages.len(),
            });
        };

        let file = File::open(page_path)?;
        let size_hint = file.metadata().map(|m| m.len()).unwrap_or(0);
        let label = page_path
            .file_name()
            .map(|s| s.to_string_lossy().into_owned())
            .unwrap_or_else(|| format!("page #{index}"));
        let bytes = read_zip_entry_capped(file, MAX_ARCHIVE_PAGE_BYTES, size_hint, &label)?;
        Ok(PagePayload::Encoded(bytes))
    }
}

/// Collect direct, non-symlink supported image files in natural filename order.
pub fn collect_direct_image_files(dir_path: &Path) -> Result<Vec<PathBuf>, ArchiveError> {
    let entries = std::fs::read_dir(dir_path)?;
    let mut files: Vec<(String, PathBuf)> = Vec::new();

    for entry in entries.flatten() {
        let Ok(ft) = entry.file_type() else {
            continue;
        };
        if !ft.is_file() || ft.is_symlink() {
            continue;
        }
        let name = entry.file_name().to_string_lossy().into_owned();
        if !is_valid_archive_image_entry(&name) {
            continue;
        }
        files.push((name, entry.path()));
    }

    files.sort_by(|(a, _), (b, _)| natural_cmp(a, b));
    Ok(files.into_iter().map(|(_, p)| p).collect())
}

#[cfg(test)]
mod tests {
    use super::*;
    use tempfile::tempdir;

    #[test]
    fn folder_container_sorts_naturally_and_ignores_non_images() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("10.jpg"), b"img10").unwrap();
        std::fs::write(dir.path().join("2.jpg"), b"img2").unwrap();
        std::fs::write(dir.path().join("1.png"), b"img1").unwrap();
        std::fs::write(dir.path().join(".hidden.jpg"), b"hidden").unwrap();
        std::fs::write(dir.path().join("notes.txt"), b"text").unwrap();
        std::fs::create_dir(dir.path().join("nested")).unwrap();
        std::fs::write(dir.path().join("nested").join("99.jpg"), b"nested").unwrap();

        let mut container = FolderContainer::open(dir.path()).unwrap();
        assert_eq!(container.format(), BookFormat::Dir);
        assert_eq!(container.page_count(), 3);

        let PagePayload::Encoded(p0) = container.load_page(0, 0, 0).unwrap() else {
            panic!("expected encoded bytes");
        };
        let PagePayload::Encoded(p1) = container.load_page(1, 0, 0).unwrap() else {
            panic!("expected encoded bytes");
        };
        let PagePayload::Encoded(p2) = container.load_page(2, 0, 0).unwrap() else {
            panic!("expected encoded bytes");
        };
        assert_eq!(p0, b"img1");
        assert_eq!(p1, b"img2");
        assert_eq!(p2, b"img10");
        assert!(matches!(
            container.load_page(3, 0, 0),
            Err(ArchiveError::PageOutOfBounds { index: 3, count: 3 })
        ));
    }

    #[test]
    fn folder_container_rejects_empty_directory() {
        let dir = tempdir().unwrap();
        std::fs::write(dir.path().join("readme.txt"), b"hello").unwrap();
        let err = FolderContainer::open(dir.path()).err().unwrap();
        assert!(matches!(err, ArchiveError::EmptyBook(_)));
    }
}
