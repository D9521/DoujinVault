//! Per-row scan state, zero-allocation scratch buffers, and lazy metadata adapters
//! shared between direct `api_dump.sqlite` streaming and sidecar index scans.

use super::OfflineMatchKind;
use super::index::LocalBookIndex;
use super::schema::DumpSchema;
use super::tags::{extract_scan_row_artists, extract_scan_row_lang_badge};
use crate::metadata::online_fetcher::fold_hanzi_variants;
use rusqlite::Row;

#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
pub(crate) struct CandidateRankKey {
    /// 3 = Cover SHA-1, 2 = Exact stripped title, 1 = Fuzzy N-gram
    pub(crate) tier: u8,
    pub(crate) effective_score: i32,
    pub(crate) has_hanzi: bool,
    pub(crate) lang_rank: u8,
    pub(crate) not_expunged: bool,
    pub(crate) neg_page_diff: i32,
    pub(crate) neg_gid: i64,
}

#[derive(Debug, Clone, Copy)]
pub(crate) struct BestCandidate {
    pub(crate) gid: i64,
    pub(crate) kind: OfflineMatchKind,
    pub(crate) rank: CandidateRankKey,
}

/// Reusable per-row scratch buffers to keep the 2.56M-row scan allocation-free.
pub(crate) struct ScanScratch {
    stamp: u32,
    seen_stamp: Vec<u32>,
    pub(crate) gram_hits: Vec<u16>,
    pub(crate) touched: Vec<usize>,
    pub(crate) exact_visited: Vec<usize>,
    pub(crate) norm_jp: String,
    pub(crate) norm_en: String,
    pub(crate) piece_buf: String,
    pub(crate) row_grams: Vec<u64>,
}

impl ScanScratch {
    pub(crate) fn new(book_count: usize) -> Self {
        Self {
            stamp: 0,
            seen_stamp: vec![0; book_count],
            gram_hits: vec![0; book_count],
            touched: Vec::with_capacity(64),
            exact_visited: Vec::with_capacity(16),
            norm_jp: String::with_capacity(128),
            norm_en: String::with_capacity(128),
            piece_buf: String::with_capacity(96),
            row_grams: Vec::with_capacity(32),
        }
    }

    pub(crate) fn reset_fuzzy(&mut self) {
        self.touched.clear();
        self.stamp = self.stamp.wrapping_add(1);
        if self.stamp == 0 {
            self.seen_stamp.fill(0);
            self.stamp = 1;
        }
    }

    pub(crate) fn bump(&mut self, book_idx: usize) {
        let Some(slot_stamp) = self.seen_stamp.get_mut(book_idx) else {
            return;
        };
        if *slot_stamp != self.stamp {
            *slot_stamp = self.stamp;
            if let Some(hit) = self.gram_hits.get_mut(book_idx) {
                *hit = 1;
            }
            self.touched.push(book_idx);
        } else if let Some(hit) = self.gram_hits.get_mut(book_idx) {
            *hit = hit.saturating_add(1);
        }
    }
}

pub(crate) struct ScanAccumulator<'a> {
    pub(crate) index: &'a LocalBookIndex,
    pub(crate) best: Vec<Option<BestCandidate>>,
    pub(crate) scratch: ScanScratch,
    pub(crate) matched_so_far: usize,
    pub(crate) sha1_hits: usize,
}

impl<'a> ScanAccumulator<'a> {
    pub(crate) fn new(index: &'a LocalBookIndex) -> Self {
        let count = index.books.len();
        Self {
            index,
            best: vec![None; count],
            scratch: ScanScratch::new(count),
            matched_so_far: 0,
            sha1_hits: 0,
        }
    }

    pub(crate) fn record_best(&mut self, book_idx: usize, cand: BestCandidate) {
        let Some(slot) = self.best.get_mut(book_idx) else {
            return;
        };
        match *slot {
            None => {
                self.matched_so_far += 1;
                if cand.kind == OfflineMatchKind::CoverSha1 {
                    self.sha1_hits += 1;
                }
                *slot = Some(cand);
            }
            Some(prev) if cand.rank > prev.rank => {
                if prev.kind != OfflineMatchKind::CoverSha1
                    && cand.kind == OfflineMatchKind::CoverSha1
                {
                    self.sha1_hits += 1;
                }
                *slot = Some(cand);
            }
            Some(_) => {}
        }
    }

    pub(crate) fn current_tier(&self, book_idx: usize) -> u8 {
        self.best
            .get(book_idx)
            .and_then(|slot| slot.map(|c| c.rank.tier))
            .unwrap_or(0)
    }
}

pub(crate) struct RowView<'a> {
    pub(crate) gid: i64,
    pub(crate) title: &'a str,
    pub(crate) title_jpn: &'a str,
    pub(crate) filecount: u32,
    pub(crate) cover_sha1: Option<&'a str>,
    pub(crate) expunged: bool,
    pub(crate) removed: bool,
}

pub(crate) trait LazyRowMeta {
    fn artists(&mut self) -> &[String];
    fn lang_badge(&mut self) -> &str;
}

pub(crate) struct DumpScanRowMeta<'a, 'stmt> {
    pub(crate) row: &'a Row<'stmt>,
    pub(crate) schema: &'a DumpSchema,
    pub(crate) artists_cache: Option<Vec<String>>,
    pub(crate) lang_cache: Option<String>,
}

impl LazyRowMeta for DumpScanRowMeta<'_, '_> {
    fn artists(&mut self) -> &[String] {
        if self.artists_cache.is_none() {
            let parsed = extract_scan_row_artists(self.row, self.schema)
                .into_iter()
                .map(|a| fold_hanzi_variants(&a.trim().to_ascii_lowercase()))
                .filter(|a| !a.is_empty())
                .collect();
            self.artists_cache = Some(parsed);
        }
        self.artists_cache.as_deref().unwrap_or(&[])
    }

    fn lang_badge(&mut self) -> &str {
        if self.lang_cache.is_none() {
            self.lang_cache = Some(extract_scan_row_lang_badge(self.row, self.schema));
        }
        self.lang_cache.as_deref().unwrap_or("")
    }
}

pub(crate) struct SidecarRowMeta<'a> {
    pub(crate) artists_raw: &'a str,
    pub(crate) lang: &'a str,
    pub(crate) artists_cache: Option<Vec<String>>,
}

impl LazyRowMeta for SidecarRowMeta<'_> {
    fn artists(&mut self) -> &[String] {
        if self.artists_cache.is_none() {
            let parsed = self
                .artists_raw
                .split('\n')
                .map(|s| fold_hanzi_variants(&s.trim().to_ascii_lowercase()))
                .filter(|s| !s.is_empty())
                .collect();
            self.artists_cache = Some(parsed);
        }
        self.artists_cache.as_deref().unwrap_or(&[])
    }

    fn lang_badge(&mut self) -> &str {
        self.lang
    }
}
