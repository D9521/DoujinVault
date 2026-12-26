//! Core library entities: books, tags, collections, roots, stats, and custom sources.

use super::{BookFormat, MetadataStatus, TagNamespace};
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

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookSummary {
    pub id: i64,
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
