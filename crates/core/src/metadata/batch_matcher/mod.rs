//! Resilient multi-source online batch metadata matcher & `batch_match.log` writer.
//!
//! Designed for large local libraries (1,000+ books):
//! - Recovers intact titles & artists from `raw_filename` on-the-fly for existing `tier0`/`unmatched` rows.
//! - Degrades gracefully from nhentai v2 to E-Hentai (cover SHA-1 + title) on 401/403/429 or repeated
//!   nhentai failures instead of aborting the entire batch.
//! - Supports batched E-Hentai `gdata` hydration (up to 25 galleries per API POST) when running in
//!   E-Hentai-only or degraded mode.
//! - Persists structured diagnostics to `<data_dir>/batch_match.log`.

mod ehentai_window;
mod log_io;
mod provider;
mod runner;

#[cfg(test)]
mod tests;

pub use log_io::read_last_summary_from_log;
pub use provider::{BatchMetadataProvider, LiveMetadataProvider};
pub use runner::{run_online_batch_match, run_online_batch_match_with_options};

use crate::db::UnmatchedBookRow;
use crate::metadata::filename_parser::{
    infer_artists_from_parent_dir, looks_like_date_token, normalize_title, parse_doujin_filename,
    split_artist_names,
};
use std::collections::HashSet;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchMode {
    /// Try nhentai API v2 first, then fall back to E-Hentai cover SHA-1 + title search.
    /// Automatically degrades to E-Hentai-only if nhentai returns 401/403/429 (when enabled).
    SmartMultiSource,
    /// Query E-Hentai only (cover SHA-1 + title search with batched `gdata`).
    EHentaiOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchRunOptions {
    /// When true (default), SmartMultiSource automatically falls back to E-Hentai SHA-1/title
    /// search when nhentai misses or fails. When false, SmartMultiSource queries nhentai only.
    pub auto_fallback_ehentai: bool,
}

impl Default for BatchRunOptions {
    fn default() -> Self {
        Self {
            auto_fallback_ehentai: true,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct BatchProgress {
    pub processed: usize,
    pub total: usize,
    pub matched_nhentai: usize,
    pub matched_ehentai: usize,
    pub not_found: usize,
    pub net_failed: usize,
    pub nhentai_degraded: bool,
    pub last_error: Option<String>,
}

impl BatchProgress {
    pub fn matched_total(&self) -> usize {
        self.matched_nhentai + self.matched_ehentai
    }

    pub fn format_status_line(&self, mode: BatchMode) -> String {
        let mut s = match mode {
            BatchMode::SmartMultiSource => {
                let prefix = if self.nhentai_degraded {
                    "智能補全[僅EH]"
                } else {
                    "智能補全"
                };
                format!(
                    "{prefix} {}/{}：成功 {}（NH {} / EH {}）｜查無 {}",
                    self.processed,
                    self.total,
                    self.matched_total(),
                    self.matched_nhentai,
                    self.matched_ehentai,
                    self.not_found
                )
            }
            BatchMode::EHentaiOnly => format!(
                "E-Hentai 補全 {}/{}：成功 {}｜查無 {}",
                self.processed, self.total, self.matched_ehentai, self.not_found
            ),
        };
        if self.net_failed > 0 {
            s.push_str(&format!("｜失敗 {}", self.net_failed));
        }
        s
    }
}

#[derive(Debug, Clone, Default)]
pub struct BatchSummary {
    pub processed: usize,
    pub total: usize,
    pub matched_nhentai: usize,
    pub matched_ehentai: usize,
    pub not_found: usize,
    pub net_failed: usize,
    pub nh_disabled_reason: Option<String>,
    pub last_error: Option<String>,
    pub stop_error: Option<String>,
    pub cancelled: bool,
}

impl BatchSummary {
    pub fn matched_total(&self) -> usize {
        self.matched_nhentai + self.matched_ehentai
    }

    /// Concise summary suitable for the persistent library status banner and Toast.
    pub fn format_summary_line(&self, mode: BatchMode) -> String {
        let state = if self.stop_error.is_some() {
            "暫停"
        } else if self.cancelled {
            "已停止"
        } else {
            "完成"
        };
        let mut line = match mode {
            BatchMode::SmartMultiSource => format!(
                "智能補全{state}（{}/{}）：成功 {}（NH {} / EH {}）｜查無 {}｜失敗 {}",
                self.processed,
                self.total,
                self.matched_total(),
                self.matched_nhentai,
                self.matched_ehentai,
                self.not_found,
                self.net_failed
            ),
            BatchMode::EHentaiOnly => format!(
                "E-Hentai 補全{state}（{}/{}）：成功 {}｜查無 {}｜失敗 {}",
                self.processed, self.total, self.matched_ehentai, self.not_found, self.net_failed
            ),
        };
        if let Some(err) = self
            .stop_error
            .as_deref()
            .or(self.nh_disabled_reason.as_deref())
            .or(self.last_error.as_deref())
        {
            let short = truncate_chars(err, 80);
            line.push_str(&format!("｜{short}"));
        }
        line
    }

    pub fn has_warning_or_error(&self) -> bool {
        self.stop_error.is_some()
            || self.nh_disabled_reason.is_some()
            || self.net_failed > 0
            || self.cancelled
    }
}

/// Resolved search query profile for a local book (re-parsed from `raw_filename` when available).
#[derive(Debug, Clone)]
pub struct ResolvedBookQuery {
    pub title: String,
    pub title_norm: String,
    pub artists: Vec<String>,
    pub language_badge: String,
}

/// Recover clean title, artist/group list, and language badge from `raw_filename` and
/// parent folder name when available, fixing previously scanned rows whose titles were
/// damaged by older bracket stripping or missing `[Artist]` headers.
pub fn resolve_book_search_profile(book: &UnmatchedBookRow) -> ResolvedBookQuery {
    let mut title = book.title.clone();
    let mut artists: Vec<String> = Vec::new();
    let mut seen: HashSet<String> = HashSet::new();
    for raw_artist in &book.artists {
        for part in split_artist_names(raw_artist) {
            let trimmed = part.trim().to_string();
            if !trimmed.is_empty()
                && !looks_like_date_token(&trimmed)
                && seen.insert(trimmed.to_ascii_lowercase())
            {
                artists.push(trimmed);
            }
        }
    }
    let mut language_badge = book.language_badge.clone();

    if !book.raw_filename.trim().is_empty() {
        let parsed = parse_doujin_filename(&book.raw_filename);
        if !parsed.title.trim().is_empty() {
            title = parsed.title;
        }
        for a in parsed.artists.into_iter().chain(parsed.group) {
            let trimmed = a.trim().to_string();
            if !trimmed.is_empty()
                && !looks_like_date_token(&trimmed)
                && seen.insert(trimmed.to_ascii_lowercase())
            {
                artists.push(trimmed);
            }
        }
        if language_badge.is_empty() && !parsed.language_badge.is_empty() {
            language_badge = parsed.language_badge;
        }
    }

    if !book.file_path.trim().is_empty() {
        for folder_artist in infer_artists_from_parent_dir(Path::new(&book.file_path)) {
            if seen.insert(folder_artist.to_ascii_lowercase()) {
                artists.push(folder_artist);
            }
        }
    }

    let title_norm = normalize_title(&title);
    ResolvedBookQuery {
        title,
        title_norm,
        artists,
        language_badge,
    }
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut iter = s.chars();
    let head: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}
