//! Confidence scoring for fetched metadata candidates against local books.

use super::{FetchedMetadata, MatchContext};
use crate::metadata::filename_parser::normalize_title;
use crate::model::TagNamespace;
use std::collections::HashMap;

/// Score a fetched candidate against local book metadata (`0..=100`).
pub fn score_candidate(
    cand: &FetchedMetadata,
    local_title_norm: &str,
    local_pages: u32,
    local_artists: &[String],
) -> u8 {
    score_candidate_detailed(
        cand,
        &MatchContext {
            local_title_norm,
            local_pages,
            local_artists,
            local_lang: "",
            hash_matched: false,
        },
    )
}

/// Detailed candidate scorer supporting exact cover SHA-1 hash hits, bilingual titles,
/// pre-hydration artist substring checks, and language version tie-breaking.
pub fn score_candidate_detailed(cand: &FetchedMetadata, ctx: &MatchContext<'_>) -> u8 {
    let title_hit = compute_title_match_strength(cand, ctx.local_title_norm);
    let artist_hit = matches_any_artist(cand, ctx.local_artists);
    let page_diff = (ctx.local_pages > 0 && cand.page_count > 0)
        .then(|| ctx.local_pages.abs_diff(cand.page_count));

    if ctx.hash_matched {
        return score_hash_matched(cand, ctx, title_hit, artist_hit, page_diff);
    }
    score_text_matched(cand, ctx, title_hit, artist_hit, page_diff)
}

fn score_hash_matched(
    cand: &FetchedMetadata,
    ctx: &MatchContext<'_>,
    title_hit: u8,
    artist_hit: bool,
    page_diff: Option<u32>,
) -> u8 {
    let mut score: i32 = 75;
    if let Some(diff) = page_diff {
        score += match diff {
            0 => 15,
            1..=2 => 12,
            3..=5 => 8,
            6..=10 => 3,
            21.. => -3,
            _ => 0,
        };
    }
    if !ctx.local_lang.is_empty() && cand.language_badge == ctx.local_lang {
        score += 6;
    } else if cand.language_badge == "中" {
        score += 4;
    }
    score += match title_hit {
        2.. => 3,
        1 => 2,
        0 => 0,
    };
    if artist_hit {
        score += 2;
    }
    score.clamp(75, 100) as u8
}

fn score_text_matched(
    cand: &FetchedMetadata,
    ctx: &MatchContext<'_>,
    title_hit: u8,
    artist_hit: bool,
    page_diff: Option<u32>,
) -> u8 {
    let mut score: i32 = 15;
    score += match title_hit {
        2 => 45,
        1 => 28,
        _ => 0,
    };
    if let Some(diff) = page_diff {
        score += match diff {
            0 => 25,
            1..=3 => 18,
            4..=6 => 8,
            16.. => -15,
            _ => 0,
        };
    }
    if artist_hit {
        score += 20;
    }
    if !ctx.local_lang.is_empty() && cand.language_badge == ctx.local_lang {
        score += 6;
    } else if ctx.local_lang.is_empty() && cand.language_badge == "中" {
        score += 3;
    }
    // Hard false-positive guard: without SHA-1 or title match, cap below auto-accept (55).
    if title_hit == 0 && !ctx.local_title_norm.is_empty() {
        score = score.min(45);
    }
    score.clamp(0, 100) as u8
}

/// Returns `2` for exact normalized title match, `1` for strong substring/similarity match, `0` otherwise.
fn compute_title_match_strength(cand: &FetchedMetadata, local_title_norm: &str) -> u8 {
    if local_title_norm.is_empty() {
        return 0;
    }
    let mut best = 0u8;
    let local_chars = local_title_norm.chars().count();
    let local_tail_digit = trailing_ascii_digits(local_title_norm);

    for raw in [&cand.title, &cand.title_jp] {
        if raw.trim().is_empty() {
            continue;
        }
        for piece in split_bilingual_pieces(raw) {
            let strength =
                score_title_piece(piece, local_title_norm, local_chars, local_tail_digit);
            if strength == 2 {
                return 2;
            }
            best = best.max(strength);
        }
    }
    best
}

fn score_title_piece(
    piece: &str,
    local_title_norm: &str,
    local_chars: usize,
    local_tail_digit: &str,
) -> u8 {
    let norm = normalize_title(piece);
    if norm.is_empty() {
        return 0;
    }
    if norm == local_title_norm {
        return 2;
    }
    let cand_tail_digit = trailing_ascii_digits(&norm);
    let conflicting_vol = !local_tail_digit.is_empty()
        && !cand_tail_digit.is_empty()
        && local_tail_digit != cand_tail_digit;
    if conflicting_vol {
        return 0;
    }
    let cand_chars = norm.chars().count();
    let min_len = local_chars.min(cand_chars);
    let max_len = local_chars.max(cand_chars);

    if min_len >= 3
        && (min_len * 2 >= max_len || min_len >= 6)
        && (norm.contains(local_title_norm) || local_title_norm.contains(&norm))
    {
        return 1;
    }
    if min_len >= 6 && dice_char_bigram_similarity(local_title_norm, &norm) >= 0.78 {
        return 1;
    }
    0
}

fn dice_char_bigram_similarity(a: &str, b: &str) -> f32 {
    let ca: Vec<char> = a.chars().collect();
    let cb: Vec<char> = b.chars().collect();
    if ca.len() < 2 || cb.len() < 2 {
        return 0.0;
    }
    let mut counts: HashMap<(char, char), usize> = HashMap::new();
    for pair in ca.windows(2) {
        *counts.entry((pair[0], pair[1])).or_insert(0) += 1;
    }
    let mut intersection = 0usize;
    for pair in cb.windows(2) {
        if let Some(c) = counts.get_mut(&(pair[0], pair[1]))
            && *c > 0
        {
            *c -= 1;
            intersection += 1;
        }
    }
    (2.0 * intersection as f32) / ((ca.len() - 1 + cb.len() - 1) as f32)
}

fn split_bilingual_pieces(raw: &str) -> Vec<&str> {
    let mut out = vec![raw];
    for sep in ['|', '｜', '～', '~', '―'] {
        if raw.contains(sep) {
            out.extend(raw.split(sep));
        }
    }
    out
}

fn trailing_ascii_digits(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut start = bytes.len();
    while start > 0 && bytes[start - 1].is_ascii_digit() {
        start -= 1;
    }
    &s[start..]
}

fn matches_any_artist(cand: &FetchedMetadata, local_artists: &[String]) -> bool {
    if local_artists.is_empty() {
        return false;
    }
    let title_en_low = cand.title.to_ascii_lowercase();
    let title_jp_low = cand.title_jp.to_ascii_lowercase();

    local_artists.iter().any(|la| {
        let low = la.trim().to_ascii_lowercase();
        if low.is_empty() {
            return false;
        }
        let in_tags = cand.tags.iter().any(|t| {
            matches!(t.namespace, TagNamespace::Artist | TagNamespace::Group)
                && (t.name == low || t.name.contains(&low) || low.contains(&t.name))
        });
        in_tags
            || (low.chars().count() >= 2
                && (title_en_low.contains(&low) || title_jp_low.contains(&low)))
    })
}
