//! Tier 1 local fuzzy search & batch matching engine for E-Hentai / ExHentai
//! offline metadata dumps (`api_dump.sqlite`).

mod index;
mod matcher;
mod scan_state;
mod schema;
mod search;
mod sidecar;
mod tags;

#[cfg(test)]
mod tests;

pub use search::{
    extract_ehentai_gid, hydrate_offline_gallery_by_gid, search_offline_book_candidates,
};
pub use sidecar::{build_offline_sidecar_index, default_sidecar_path, inspect_offline_sidecar};
pub use tags::{extract_eh_thumb_sha1, parse_dump_tags_legacy, parse_python_tag_list};

use crate::db::Database;
use crate::error::MetadataError;
use crate::model::TagNamespace;
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::AtomicBool;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfflineMatchKind {
    CoverSha1,
    ExactTitle,
    FuzzyNgram,
}

impl OfflineMatchKind {
    pub fn as_label(self) -> &'static str {
        match self {
            Self::CoverSha1 => "SHA-1",
            Self::ExactTitle => "精確標題",
            Self::FuzzyNgram => "模糊重排",
        }
    }
}

#[derive(Debug, Clone)]
pub struct OfflineMatchedEntry {
    pub book_id: i64,
    pub raw_filename: String,
    pub local_pages: u32,
    pub matched_gid: i64,
    pub matched_title: String,
    pub matched_title_jp: String,
    pub matched_pages: u32,
    pub source_url: String,
    pub match_kind: OfflineMatchKind,
}

#[derive(Debug, Clone)]
pub struct OfflineMatchSummary {
    pub scanned_unmatched: usize,
    pub matched_count: usize,
    pub matched_by_sha1: usize,
    pub matched_by_exact_title: usize,
    pub matched_by_fuzzy: usize,
    pub cancelled: bool,
    pub elapsed_ms: u64,
    pub matched_entries: Vec<OfflineMatchedEntry>,
}

impl OfflineMatchSummary {
    pub(crate) fn empty(elapsed_ms: u64, cancelled: bool) -> Self {
        Self {
            scanned_unmatched: 0,
            matched_count: 0,
            matched_by_sha1: 0,
            matched_by_exact_title: 0,
            matched_by_fuzzy: 0,
            cancelled,
            elapsed_ms,
            matched_entries: Vec::new(),
        }
    }
}

#[derive(Debug, Clone, Copy)]
pub struct OfflineMatchProgress {
    pub scanned_rows: u64,
    pub estimated_total_rows: u64,
    pub matched_so_far: usize,
    pub sha1_hits: usize,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfflineSidecarStatus {
    NotConfigured,
    Missing,
    Stale,
    Ready {
        indexed_rows: u64,
        sidecar_bytes: u64,
    },
}

#[derive(Debug, Clone, Copy)]
pub struct OfflineSidecarProgress {
    pub indexed_rows: u64,
    pub estimated_total_rows: u64,
}

#[derive(Debug, Clone, Copy)]
pub struct OfflineSidecarReport {
    pub indexed_rows: u64,
    pub cancelled: bool,
    pub elapsed_ms: u64,
}

#[derive(Debug, Clone)]
pub struct OfflineSearchRequest<'a> {
    pub title: &'a str,
    pub extra_titles: &'a [String],
    pub artists: &'a [String],
    pub local_pages: u32,
    pub local_lang: &'a str,
    pub cover_sha1: &'a str,
    pub max_results: usize,
    pub prehydrate_limit: usize,
}

/// Match all `unmatched`/`tier0` books in `db` against an offline E-Hentai `api_dump.sqlite`
/// using the three-path fused engine (backward-compatible 3-argument entry point).
pub fn run_offline_batch_match(
    db: &mut Database,
    offline_db_path: &Path,
    translation_dict: Option<&HashMap<(TagNamespace, String), String>>,
) -> Result<OfflineMatchSummary, MetadataError> {
    run_offline_batch_match_with_options(db, offline_db_path, None, translation_dict, None, |_| {})
}

/// Match all `unmatched`/`tier0` books in `db` against an offline E-Hentai `api_dump.sqlite`,
/// with optional sidecar acceleration, cooperative cancellation, and progress reporting.
pub fn run_offline_batch_match_with_options<F>(
    db: &mut Database,
    offline_db_path: &Path,
    sidecar_path: Option<&Path>,
    translation_dict: Option<&HashMap<(TagNamespace, String), String>>,
    cancel: Option<&AtomicBool>,
    on_progress: F,
) -> Result<OfflineMatchSummary, MetadataError>
where
    F: FnMut(OfflineMatchProgress),
{
    matcher::execute_offline_batch_match(
        db,
        offline_db_path,
        sidecar_path,
        translation_dict,
        cancel,
        on_progress,
    )
}
