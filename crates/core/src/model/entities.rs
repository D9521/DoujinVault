//! Core library entities: books, tags, collections, roots, stats, and custom sources.

use super::{
    BookFormat, MetadataStatus, ReadingDirection, TagNamespace, TitleDisplayMode, ViewMode,
};
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomMetadataSource {
    pub id: i64,
    pub name: String,
    pub search_url_template: String,
    pub api_key: String,
    pub enabled: bool,
}

impl fmt::Debug for CustomMetadataSource {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("CustomMetadataSource")
            .field("id", &self.id)
            .field("name", &self.name)
            .field("search_url_template", &self.search_url_template)
            .field(
                "api_key",
                &if self.api_key.is_empty() {
                    ""
                } else {
                    "[REDACTED]"
                },
            )
            .field("enabled", &self.enabled)
            .finish()
    }
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagInput {
    pub namespace: TagNamespace,
    pub name: String,
    pub name_zh: Option<String>,
}

impl TagInput {
    pub fn new(namespace: TagNamespace, name: impl Into<String>) -> Self {
        Self {
            namespace,
            name: name.into().trim().to_ascii_lowercase(),
            name_zh: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag {
    pub id: i64,
    pub namespace: TagNamespace,
    pub name: String,
    pub name_zh: String,
    pub book_count: i64,
}

impl Tag {
    pub fn display_label(&self) -> &str {
        if self.name_zh.is_empty() {
            &self.name
        } else {
            &self.name_zh
        }
    }
}

/// Strip only known manga archive extensions (`.cbz`/`.zip`/`.cbr`/`.rar`/`.epub`/`.pdf`)
/// while preserving the rest of the original filename verbatim (including dots in titles).
pub fn display_filename_stem<'a>(raw_filename: &'a str, fallback_title: &'a str) -> &'a str {
    let trimmed = raw_filename.trim();
    if trimmed.is_empty() {
        return fallback_title;
    }
    if let Some((stem, ext)) = trimmed.rsplit_once('.')
        && !stem.is_empty()
        && BookFormat::from_extension(ext).is_some()
    {
        return stem;
    }
    trimmed
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookSummary {
    pub id: i64,
    pub raw_filename: String,
    pub title: String,
    pub title_jp: String,
    pub file_format: BookFormat,
    pub page_count: u32,
    pub language_badge: String,
    pub thumb_rel_path: String,
    pub rating: u8,
    pub last_read_page: u32,
    pub is_favorited: bool,
}

impl BookSummary {
    pub fn display_title(&self, mode: TitleDisplayMode) -> &str {
        match mode {
            TitleDisplayMode::OriginalFilename => {
                display_filename_stem(&self.raw_filename, &self.title)
            }
            TitleDisplayMode::PreferJapanese if !self.title_jp.trim().is_empty() => &self.title_jp,
            TitleDisplayMode::Standard | TitleDisplayMode::PreferJapanese => &self.title,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookDetail {
    pub id: i64,
    pub file_path: String,
    pub file_format: BookFormat,
    pub file_size: u64,
    pub raw_filename: String,
    pub title: String,
    pub title_jp: String,
    pub page_count: u32,
    pub cover_page_index: u32,
    pub cover_sha1: String,
    pub thumb_rel_path: String,
    pub language_badge: String,
    pub rating: u8,
    pub last_read_page: u32,
    pub last_read_at: Option<i64>,
    pub metadata_status: MetadataStatus,
    pub nh_not_found: bool,
    pub source_url: String,
    pub imported_at: i64,
    pub tags: Vec<Tag>,
    pub collection_ids: Vec<i64>,
}

impl BookDetail {
    pub fn display_title(&self, mode: TitleDisplayMode) -> &str {
        match mode {
            TitleDisplayMode::OriginalFilename => {
                display_filename_stem(&self.raw_filename, &self.title)
            }
            TitleDisplayMode::PreferJapanese if !self.title_jp.trim().is_empty() => &self.title_jp,
            TitleDisplayMode::Standard | TitleDisplayMode::PreferJapanese => &self.title,
        }
    }

    /// Resolve `(primary_title, secondary_title)` for detail views.
    /// In `OriginalFilename` mode, display only the exact original filename stem as the primary
    /// heading without showing an invented or renamed English title alongside it.
    pub fn display_titles(&self, mode: TitleDisplayMode) -> (String, String) {
        match mode {
            TitleDisplayMode::OriginalFilename => (
                display_filename_stem(&self.raw_filename, &self.title).to_string(),
                String::new(),
            ),
            TitleDisplayMode::PreferJapanese if !self.title_jp.trim().is_empty() => {
                (self.title_jp.clone(), self.title.clone())
            }
            TitleDisplayMode::Standard | TitleDisplayMode::PreferJapanese => {
                (self.title.clone(), self.title_jp.clone())
            }
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Collection {
    pub id: i64,
    pub name: String,
    pub book_count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryRoot {
    pub id: i64,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryStats {
    pub total_books: i64,
    pub unmatched_books: i64,
    pub pending_unmatched_books: i64,
    pub not_found_books: i64,
    pub recent_books: i64,
    pub total_tags: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Default)]
pub struct BookReaderPrefs {
    pub view_mode: Option<ViewMode>,
    pub reading_direction: Option<ReadingDirection>,
    pub double_page_offset: u8,
    pub double_page_single_cover: Option<bool>,
    pub strip_width_px: Option<u32>,
}

impl BookReaderPrefs {
    pub fn is_empty(&self) -> bool {
        self.view_mode.is_none()
            && self.reading_direction.is_none()
            && self.double_page_offset == 0
            && self.double_page_single_cover.is_none()
            && self.strip_width_px.is_none()
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookBookmark {
    pub book_id: i64,
    pub page_index: u32,
    pub note: String,
    pub created_at: i64,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum DuplicateReason {
    ExactCoverSha1,
    SimilarTitle,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DuplicateGroup {
    pub reason: DuplicateReason,
    pub key: String,
    pub books: Vec<BookSummary>,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct WindowGeometry {
    pub x: i32,
    pub y: i32,
    pub width: u32,
    pub height: u32,
    pub maximized: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SearchHistoryEntry {
    pub query: String,
    pub used_at: i64,
    pub use_count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct SmartCollection {
    pub id: i64,
    pub name: String,
    pub query_text: String,
}
