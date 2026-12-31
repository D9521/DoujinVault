//! Lightweight in-memory query index over unmatched local books (`O(unmatched_books)` RAM),
//! 8 KiB L1-cache Bloom prefilter, lossless 63-bit CJK 3-gram / ASCII 4-gram extractor,
//! zero-allocation single-pass title normalizer, and strict fuzzy/volume/platform guards.

use crate::db::UnmatchedBookRow;
use crate::metadata::filename_parser::{
    infer_artists_from_parent_dir, is_cjk, parse_doujin_filename, to_halfwidth_ascii,
};
use crate::metadata::online_fetcher::{
    PoolIdfIndex, TitleEvaluation, VolumeRelation, canonical_title_norm, check_volume_relation,
    evaluate_title_piece, extract_weighted_features, fold_hanzi_char, fold_hanzi_variants,
    is_volume_one_equivalent, kana_to_romaji_variants, normalize_artists, split_bilingual_pieces,
};
use std::collections::HashMap;
use std::path::Path;

pub(crate) const PAGE_BUCKET_TOLERANCE: u32 = 5;
const MAX_GRAM_DF: usize = 18;
const BLOOM_WORDS: usize = 1024; // 65,536 bits = 8 KiB (fits inside L1 CPU cache)

/// Platform/placeholder titles that must never auto-match purely on substring containment.
const GENERIC_PLATFORM_TITLES: &[&str] = &[
    "fantia",
    "fanbox",
    "pixiv",
    "patreon",
    "skeb",
    "twitter",
    "gumroad",
    "subscribestar",
    "fantiaまとめ",
    "fanboxまとめ",
    "pixivまとめ",
    "cg集",
    "イラスト集",
    "落書きまとめ",
];

#[derive(Debug, Clone)]
pub(crate) struct LocalNormEntry {
    pub(crate) norm: String,
    pub(crate) char_len: usize,
    pub(crate) features: HashMap<String, f32>,
}

#[derive(Debug, Clone)]
pub(crate) struct LocalBookTarget {
    pub(crate) book_id: i64,
    pub(crate) raw_filename: String,
    pub(crate) page_count: u32,
    pub(crate) lang_badge: String,
    pub(crate) norms: Vec<LocalNormEntry>,
    pub(crate) expanded_artists: Vec<String>,
}

pub(crate) struct LocalBookIndex {
    pub(crate) books: Vec<LocalBookTarget>,
    pub(crate) book_page_counts: Vec<u32>,
    pub(crate) by_sha1: HashMap<String, Vec<usize>>,
    pub(crate) by_exact_norm: HashMap<String, Vec<usize>>,
    pub(crate) by_page_bucket: HashMap<u32, Vec<usize>>,
    pub(crate) gram_postings: HashMap<u64, Vec<usize>>,
    pub(crate) gram_bloom: Box<[u64; BLOOM_WORDS]>,
    pub(crate) has_zero_page_books: bool,
}

impl LocalBookIndex {
    pub(crate) fn build(unmatched: Vec<UnmatchedBookRow>) -> Self {
        let mut books = Vec::with_capacity(unmatched.len());
        let mut book_page_counts = Vec::with_capacity(unmatched.len());
        let mut by_sha1: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_exact_norm: HashMap<String, Vec<usize>> = HashMap::new();
        let mut by_page_bucket: HashMap<u32, Vec<usize>> = HashMap::new();
        let mut gram_postings: HashMap<u64, Vec<usize>> = HashMap::new();
        let mut has_zero_page_books = false;

        for row in unmatched {
            let book_idx = books.len();
            let target = build_local_target(&row);

            let sha1_low = row.cover_sha1.trim().to_ascii_lowercase();
            if sha1_low.len() == 40 {
                by_sha1.entry(sha1_low).or_default().push(book_idx);
            }

            if target.page_count == 0 {
                has_zero_page_books = true;
            } else {
                let lo = target.page_count.saturating_sub(PAGE_BUCKET_TOLERANCE);
                let hi = target.page_count.saturating_add(PAGE_BUCKET_TOLERANCE);
                for p in lo..=hi {
                    by_page_bucket.entry(p).or_default().push(book_idx);
                }
            }

            let mut book_grams: Vec<u64> = Vec::new();
            for entry in &target.norms {
                by_exact_norm
                    .entry(entry.norm.clone())
                    .or_default()
                    .push(book_idx);
                if let Some(stem) = strip_trailing_vol_one(&entry.norm) {
                    by_exact_norm
                        .entry(stem.to_string())
                        .or_default()
                        .push(book_idx);
                }
                if entry.char_len >= 4 {
                    push_discriminative_grams(&entry.norm, &mut book_grams);
                }
            }
            book_grams.sort_unstable();
            book_grams.dedup();
            for key in book_grams {
                gram_postings.entry(key).or_default().push(book_idx);
            }

            book_page_counts.push(target.page_count);
            books.push(target);
        }

        // Prune overly frequent boilerplate grams (automatic IDF cutoff).
        gram_postings.retain(|_, list| list.len() <= MAX_GRAM_DF);

        let mut gram_bloom = Box::new([0u64; BLOOM_WORDS]);
        for &key in gram_postings.keys() {
            let h = fast_mix64(key);
            let word = (h as usize) & (BLOOM_WORDS - 1);
            let bit = ((h >> 16) as u32) & 63;
            gram_bloom[word] |= 1u64 << bit;
        }

        Self {
            books,
            book_page_counts,
            by_sha1,
            by_exact_norm,
            by_page_bucket,
            gram_postings,
            gram_bloom,
            has_zero_page_books,
        }
    }

    #[inline]
    pub(crate) fn bloom_may_contain(&self, key: u64) -> bool {
        let h = fast_mix64(key);
        let word = (h as usize) & (BLOOM_WORDS - 1);
        let bit = ((h >> 16) as u32) & 63;
        (self.gram_bloom[word] & (1u64 << bit)) != 0
    }
}

#[inline]
fn fast_mix64(mut x: u64) -> u64 {
    x ^= x >> 30;
    x = x.wrapping_mul(0xbf58_476d_1ce4_e5b9);
    x ^= x >> 27;
    x = x.wrapping_mul(0x94d0_49bb_1331_11eb);
    x ^ (x >> 31)
}

fn build_local_target(row: &UnmatchedBookRow) -> LocalBookTarget {
    let mut norm_strings: Vec<String> = Vec::new();
    if !row.title_norm.trim().is_empty() {
        let folded = fold_hanzi_variants(row.title_norm.trim());
        if !folded.is_empty() {
            norm_strings.push(folded);
        }
    }
    let mut push_norm = |raw: &str| {
        for piece in split_offline_title_pieces(raw) {
            let n = canonical_title_norm(piece);
            if !n.is_empty() && !norm_strings.iter().any(|e| e == &n) {
                norm_strings.push(n);
            }
        }
    };
    push_norm(&row.title);

    let mut raw_artists = row.artists.clone();
    let mut lang_badge = row.language_badge.clone();
    if !row.raw_filename.trim().is_empty() {
        let parsed = parse_doujin_filename(&row.raw_filename);
        push_norm(&parsed.title);
        raw_artists.extend(parsed.artists);
        if let Some(group) = parsed.group {
            raw_artists.push(group);
        }
        if lang_badge.is_empty() && !parsed.language_badge.is_empty() {
            lang_badge = parsed.language_badge;
        }
    }
    if !row.file_path.trim().is_empty() {
        raw_artists.extend(infer_artists_from_parent_dir(Path::new(&row.file_path)));
    }

    let expanded_artists = expand_local_artists(&raw_artists);
    let norms = norm_strings
        .into_iter()
        .map(|norm| {
            let char_len = norm.chars().count();
            let features = extract_weighted_features(&norm);
            LocalNormEntry {
                norm,
                char_len,
                features,
            }
        })
        .collect();

    LocalBookTarget {
        book_id: row.id,
        raw_filename: row.raw_filename.clone(),
        page_count: row.page_count,
        lang_badge,
        norms,
        expanded_artists,
    }
}

fn expand_local_artists(raw_artists: &[String]) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for artist in normalize_artists(raw_artists) {
        let low = fold_hanzi_variants(&artist.trim().to_ascii_lowercase());
        if low.chars().count() >= 2 && !out.iter().any(|e| e == &low) {
            out.push(low);
        }
        for romaji in kana_to_romaji_variants(&artist) {
            let r_low = romaji.trim().to_ascii_lowercase();
            if r_low.len() >= 2 && !out.iter().any(|e| e == &r_low) {
                out.push(r_low);
            }
        }
    }
    out
}

pub(crate) fn split_offline_title_pieces(raw: &str) -> Vec<&str> {
    let mut out = split_bilingual_pieces(raw);
    if raw.contains(" _ ") {
        out.extend(raw.split(" _ "));
    }
    if raw.contains(" / ") {
        out.extend(raw.split(" / "));
    }
    out
}

pub(crate) fn has_bilingual_separator(raw: &str) -> bool {
    raw.contains(['|', '｜', '～', '~', '―', '─']) || raw.contains(" _ ") || raw.contains(" / ")
}

/// Zero-allocation single-pass core title extractor & normalizer for the 2.56M-row hot loop.
pub(crate) fn fast_strip_and_fold_into(raw: &str, out: &mut String) {
    out.clear();
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return;
    }
    let core = strip_outer_bracket_slices(trimmed);
    let slice = if core.is_empty() { trimmed } else { core };
    for ch in slice.chars() {
        if matches!(
            ch,
            '○' | '〇' | '●' | '◯' | '◎' | '×' | '✕' | '✖' | '＊' | '*'
        ) {
            continue;
        }
        let hw = to_halfwidth_ascii(ch);
        if hw.is_ascii_alphanumeric() {
            out.push(hw.to_ascii_lowercase());
        } else if is_cjk(hw) {
            out.push(fold_hanzi_char(hw));
        } else if hw.is_alphanumeric() {
            for lc in hw.to_lowercase() {
                out.push(lc);
            }
        }
    }
}

fn strip_outer_bracket_slices(mut s: &str) -> &str {
    loop {
        s = s.trim_start();
        let Some(first) = s.chars().next() else {
            return "";
        };
        let Some(close) = matching_bracket_close(first) else {
            break;
        };
        let Some(after) = skip_balanced_forward(s, first, close) else {
            break;
        };
        let rest = s.get(after..).unwrap_or("").trim_start();
        if rest.is_empty() {
            break;
        }
        s = rest;
    }
    loop {
        s = s.trim_end();
        let Some(last) = s.chars().next_back() else {
            return "";
        };
        let Some(open) = matching_bracket_open(last) else {
            break;
        };
        let Some(before) = skip_balanced_backward(s, open, last) else {
            break;
        };
        let head = s.get(..before).unwrap_or("").trim_end();
        if head.is_empty() {
            break;
        }
        s = head;
    }
    s
}

fn matching_bracket_close(open: char) -> Option<char> {
    match open {
        '(' => Some(')'),
        '[' => Some(']'),
        '{' => Some('}'),
        '（' => Some('）'),
        '［' => Some('］'),
        '【' => Some('】'),
        _ => None,
    }
}

fn matching_bracket_open(close: char) -> Option<char> {
    match close {
        ')' => Some('('),
        ']' => Some('['),
        '}' => Some('{'),
        '）' => Some('（'),
        '］' => Some('［'),
        '】' => Some('【'),
        _ => None,
    }
}

fn skip_balanced_forward(s: &str, open: char, close: char) -> Option<usize> {
    let mut depth = 0u32;
    for (idx, ch) in s.char_indices() {
        if ch == open {
            depth += 1;
        } else if ch == close {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(idx + ch.len_utf8());
            }
        }
    }
    None
}

fn skip_balanced_backward(s: &str, open: char, close: char) -> Option<usize> {
    let mut depth = 0u32;
    for (idx, ch) in s.char_indices().rev() {
        if ch == close {
            depth += 1;
        } else if ch == open {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                return Some(idx);
            }
        }
    }
    None
}

/// Emit high-entropy discriminative grams, optionally prefiltered through the L1 Bloom filter
/// so non-matching grams never enter the buffer or trigger sorting.
pub(crate) fn push_discriminative_grams_filtered(
    norm: &str,
    bloom: Option<&LocalBookIndex>,
    out: &mut Vec<u64>,
) {
    let mut c_win = ['\0'; 3];
    let mut c_len = 0usize;
    let mut a_win = [0u8; 4];
    let mut a_len = 0usize;

    for ch in norm.chars() {
        if c_len < 3 {
            c_win[c_len] = ch;
            c_len += 1;
        } else {
            c_win.rotate_left(1);
            c_win[2] = ch;
        }
        if c_len == 3 && !(c_win[0].is_ascii() && c_win[1].is_ascii() && c_win[2].is_ascii()) {
            let packed = (u64::from(u32::from(c_win[0])) << 42)
                | (u64::from(u32::from(c_win[1])) << 21)
                | u64::from(u32::from(c_win[2]));
            if bloom.is_none_or(|idx| idx.bloom_may_contain(packed)) {
                out.push(packed);
            }
        }

        if ch.is_ascii() {
            let b = ch as u8;
            if a_len < 4 {
                a_win[a_len] = b;
                a_len += 1;
            } else {
                a_win.rotate_left(1);
                a_win[3] = b;
            }
            if a_len == 4 {
                let packed = (1u64 << 63)
                    | (u64::from(a_win[0]) << 24)
                    | (u64::from(a_win[1]) << 16)
                    | (u64::from(a_win[2]) << 8)
                    | u64::from(a_win[3]);
                if bloom.is_none_or(|idx| idx.bloom_may_contain(packed)) {
                    out.push(packed);
                }
            }
        } else {
            a_len = 0;
        }
    }
}

pub(crate) fn push_discriminative_grams(norm: &str, out: &mut Vec<u64>) {
    push_discriminative_grams_filtered(norm, None, out);
}

pub(crate) fn extract_row_title_norms(title: &str, title_jpn: &str) -> Vec<String> {
    let mut out = Vec::with_capacity(4);
    for raw in [title_jpn, title] {
        let trimmed = raw.trim();
        if trimmed.is_empty() {
            continue;
        }
        for piece in split_offline_title_pieces(trimmed) {
            let norm = canonical_title_norm(piece);
            if !norm.is_empty() && !out.iter().any(|e| e == &norm) {
                out.push(norm);
            }
        }
    }
    out
}

pub(crate) fn verify_exact_norm_alignment(
    local: &LocalBookTarget,
    row_norms: &[String],
) -> Option<usize> {
    let mut best_len: Option<usize> = None;
    for l_entry in &local.norms {
        for r_norm in row_norms {
            if check_volume_relation(&l_entry.norm, r_norm) == VolumeRelation::Conflict {
                continue;
            }
            if l_entry.norm == *r_norm || is_volume_one_equivalent(&l_entry.norm, r_norm) {
                let len = l_entry.char_len.min(r_norm.chars().count());
                best_len = Some(best_len.map_or(len, |prev| prev.max(len)));
            }
        }
    }
    best_len
}

pub(crate) fn exact_short_title_guard(char_len: usize, artist_hit: bool, page_diff: u32) -> bool {
    match char_len {
        0 => false,
        1..=2 => artist_hit && page_diff <= 2,
        3 => artist_hit || page_diff <= 2,
        _ => true,
    }
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct FuzzyAlignment {
    pub(crate) eval: TitleEvaluation,
    pub(crate) min_len: usize,
    pub(crate) max_len: usize,
    pub(crate) generic_title: bool,
}

pub(crate) fn evaluate_fuzzy_title_alignment(
    local: &LocalBookTarget,
    row_norms: &[String],
    idf: &PoolIdfIndex,
) -> FuzzyAlignment {
    let mut best = FuzzyAlignment::default();
    let mut any_conflict = false;

    for l_entry in &local.norms {
        if l_entry.char_len < 4 {
            continue;
        }
        for r_norm in row_norms {
            let r_len = r_norm.chars().count();
            if r_len < 4 {
                continue;
            }
            let eval = evaluate_title_piece(
                r_norm,
                &l_entry.norm,
                l_entry.char_len,
                &l_entry.features,
                idf,
            );
            if eval.volume_conflict {
                any_conflict = true;
                continue;
            }
            if eval.similarity > best.eval.similarity
                || (eval.strong_match
                    && !best.eval.strong_match
                    && eval.similarity >= best.eval.similarity)
            {
                best = FuzzyAlignment {
                    eval,
                    min_len: l_entry.char_len.min(r_len),
                    max_len: l_entry.char_len.max(r_len),
                    generic_title: is_generic_platform_title(&l_entry.norm)
                        || is_generic_platform_title(r_norm),
                };
            }
        }
    }

    if best.eval.similarity < 0.01 && any_conflict {
        best.eval.volume_conflict = true;
    }
    best
}

pub(crate) fn passes_fuzzy_auto_threshold(
    align: FuzzyAlignment,
    artist_hit: bool,
    page_diff: u32,
    local_pages: u32,
    row_pages: u32,
) -> bool {
    if align.eval.volume_conflict || align.min_len < 4 || align.generic_title {
        return false;
    }
    if local_pages == 0 || row_pages == 0 {
        return artist_hit && align.min_len >= 6 && align.eval.similarity >= 0.82;
    }
    if page_diff > PAGE_BUCKET_TOLERANCE {
        return false;
    }
    if artist_hit {
        return (align.eval.strong_match && align.eval.similarity >= 0.65)
            || align.eval.similarity >= 0.72;
    }
    // Without artist match, require balanced length ratio (>= 0.55) to reject short substring noise.
    align.min_len >= 5
        && align.min_len * 20 >= align.max_len * 11
        && page_diff <= 3
        && ((align.eval.strong_match && align.eval.similarity >= 0.78)
            || align.eval.similarity >= 0.84)
}

pub(crate) fn row_matches_any_artist(
    row_artists: &[String],
    title: &str,
    title_jpn: &str,
    local: &LocalBookTarget,
) -> bool {
    if local.expanded_artists.is_empty() {
        return false;
    }
    let t_en = fold_hanzi_variants(&title.to_ascii_lowercase());
    let t_jp = fold_hanzi_variants(&title_jpn.to_ascii_lowercase());

    for la in &local.expanded_artists {
        let in_tags = row_artists
            .iter()
            .any(|ra| ra == la || ra.contains(la.as_str()) || la.contains(ra.as_str()));
        if in_tags {
            return true;
        }
        if la.chars().count() >= 2 && (t_en.contains(la.as_str()) || t_jp.contains(la.as_str())) {
            return true;
        }
    }
    false
}

pub(crate) fn strip_trailing_vol_one(norm: &str) -> Option<&str> {
    let rest = norm.strip_suffix('1')?;
    if rest.is_empty() || rest.as_bytes().last().is_some_and(u8::is_ascii_digit) {
        None
    } else {
        Some(rest)
    }
}

fn is_generic_platform_title(norm: &str) -> bool {
    GENERIC_PLATFORM_TITLES.contains(&norm)
}
