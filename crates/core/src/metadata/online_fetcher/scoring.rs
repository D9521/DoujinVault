//! Confidence scoring for fetched metadata candidates against local books,
//! combining Hanzi (漢字) title priority, pool-IDF fuzzy title evaluation,
//! strict volume-conflict guards, continuous page proximity, and cover visual verification.

use super::kana::kana_to_romaji_variants;
use super::query::normalize_artists;
use super::rerank::{
    PoolIdfIndex, TitleEvaluation, canonical_title_norm, continuous_page_score,
    evaluate_candidate_titles, fold_hanzi_variants,
};
use super::{FetchedMetadata, MatchContext};
use crate::model::TagNamespace;

/// Returns `true` if `s` contains at least one CJK Hanzi / Kanji ideograph (`漢字`).
pub fn has_hanzi(s: &str) -> bool {
    s.chars().any(|c| {
        matches!(
            c as u32,
            0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xF900..=0xFAFF
        )
    })
}

/// Returns `true` if a candidate carries a Hanzi/Kanji title in either `title_jp` or `title`.
pub fn candidate_has_hanzi(cand: &FetchedMetadata) -> bool {
    has_hanzi(&cand.title_jp) || has_hanzi(&cand.title)
}

/// Sort candidates using an independent scalar sort key (`Ord` total order) so higher
/// confidence and visual cover verification win while close matches (`<= 4` pts apart)
/// prefer Hanzi titles (`漢字`) and matching/Chinese editions without ever violating
/// strict weak ordering.
pub fn sort_candidates_prefer_hanzi(list: &mut [FetchedMetadata], local_lang: &str) {
    list.sort_by_key(|cand| {
        let has_hanzi = candidate_has_hanzi(cand);
        let lang_rank = language_priority_rank(&cand.language_badge, local_lang);
        let bonus = u16::from(if has_hanzi { 4u8 } else { 0u8 })
            + u16::from(if cand.visual_verified { 6u8 } else { 0u8 })
            + u16::from(match lang_rank {
                3 => 2u8,
                2 => 1u8,
                _ => 0u8,
            });
        let effective_score = u16::from(cand.confidence) + bonus;
        std::cmp::Reverse((
            effective_score,
            cand.visual_verified,
            has_hanzi,
            lang_rank,
            cand.confidence,
        ))
    });
}

pub(crate) fn language_priority_rank(cand_lang: &str, local_lang: &str) -> u8 {
    if !local_lang.is_empty() && cand_lang == local_lang {
        return 3;
    }
    match cand_lang {
        "中" => 2,
        "日" => 1,
        _ => 0,
    }
}

/// Score a visually cover-verified candidate (`84..=100`), bypassing the text-only cap
/// while still prioritizing Hanzi titles, matching page counts, and Chinese/matching editions.
pub(crate) fn score_visual_verified(
    cand: &FetchedMetadata,
    visual_similarity: u8,
    local_pages: u32,
    local_lang: &str,
) -> u8 {
    let mut score: i32 = 82 + i32::from(visual_similarity.saturating_sub(74) / 3);
    if local_pages > 0 && cand.page_count > 0 {
        score += match local_pages.abs_diff(cand.page_count) {
            0 => 10,
            1..=2 => 7,
            3..=5 => 4,
            12.. => -4,
            _ => 0,
        };
    }
    if candidate_has_hanzi(cand) {
        score += 5;
    }
    if !local_lang.is_empty() && cand.language_badge == local_lang {
        score += 4;
    } else if cand.language_badge == "中" {
        score += 3;
    }
    score.clamp(84, 100) as u8
}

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
/// Hanzi title priority, CJK variant folding, strict volume-conflict guards,
/// fuzzy N-gram similarity, and language tie-breaking.
pub fn score_candidate_detailed(cand: &FetchedMetadata, ctx: &MatchContext<'_>) -> u8 {
    let local_norms = if ctx.local_title_norm.is_empty() {
        Vec::new()
    } else {
        vec![canonical_title_norm(ctx.local_title_norm)]
    };
    score_candidate_with_idf(cand, ctx, &local_norms, &PoolIdfIndex::empty())
}

pub(crate) fn score_candidate_with_idf(
    cand: &FetchedMetadata,
    ctx: &MatchContext<'_>,
    local_norms: &[String],
    idf: &PoolIdfIndex,
) -> u8 {
    let title_eval = evaluate_candidate_titles(cand, local_norms, idf);
    let artist_hit = matches_any_artist(cand, ctx.local_artists);

    if ctx.hash_matched {
        return score_hash_matched(cand, ctx, title_eval, artist_hit);
    }
    score_text_matched(cand, ctx, title_eval, artist_hit)
}

/// Returns `true` when the candidate has an exact normalized title match (including volume-1
/// equivalence, zero volume conflict) against `local_norms`.
pub(crate) fn is_exact_title_and_volume_match(
    cand: &FetchedMetadata,
    local_norms: &[String],
) -> bool {
    let eval = evaluate_candidate_titles(cand, local_norms, &PoolIdfIndex::empty());
    eval.exact_match && !eval.volume_conflict
}

fn score_hash_matched(
    cand: &FetchedMetadata,
    ctx: &MatchContext<'_>,
    title_eval: TitleEvaluation,
    artist_hit: bool,
) -> u8 {
    let mut score: f32 = 75.0;
    if ctx.local_pages > 0 && cand.page_count > 0 {
        score += match ctx.local_pages.abs_diff(cand.page_count) {
            0 => 14.0,
            1..=2 => 11.0,
            3..=5 => 7.0,
            6..=10 => 3.0,
            21.. => -3.0,
            _ => 0.0,
        };
    }
    if candidate_has_hanzi(cand) {
        score += 5.0;
    }
    if !ctx.local_lang.is_empty() && cand.language_badge == ctx.local_lang {
        score += 6.0;
    } else if cand.language_badge == "中" {
        score += 4.0;
    }
    if title_eval.exact_match {
        score += 3.0;
    } else if title_eval.strong_match || title_eval.similarity >= 0.45 {
        score += 2.0;
    }
    if artist_hit {
        score += 2.0;
    }
    score.round().clamp(75.0, 100.0) as u8
}

fn score_text_matched(
    cand: &FetchedMetadata,
    ctx: &MatchContext<'_>,
    title_eval: TitleEvaluation,
    artist_hit: bool,
) -> u8 {
    let pages_close = ctx.local_pages > 0
        && cand.page_count > 0
        && ctx.local_pages.abs_diff(cand.page_count) <= 3;

    let title_points = compute_title_points(title_eval, artist_hit, pages_close);
    let mut score: f32 = 12.0 + title_points;

    score += continuous_page_score(ctx.local_pages, cand.page_count);
    if artist_hit {
        score += 20.0;
    }
    if candidate_has_hanzi(cand) {
        score += 5.0;
    }
    if !ctx.local_lang.is_empty() && cand.language_badge == ctx.local_lang {
        score += 6.0;
    } else if ctx.local_lang.is_empty() && cand.language_badge == "中" {
        score += 3.0;
    }

    if title_eval.volume_conflict {
        score = (score - 12.0).min(38.0);
    } else if title_points < 16.0 && !ctx.local_title_norm.is_empty() {
        // Hard false-positive guard: without SHA-1, visual cover match, or meaningful
        // title match, cap strictly below batch auto-accept (55).
        score = score.min(45.0);
    }
    score.round().clamp(0.0, 100.0) as u8
}

fn compute_title_points(eval: TitleEvaluation, artist_hit: bool, pages_close: bool) -> f32 {
    if eval.volume_conflict {
        return 0.0;
    }
    if eval.exact_match {
        return 48.0;
    }
    if eval.strong_match {
        return (26.0 + 20.0 * eval.similarity).clamp(26.0, 45.0);
    }
    let min_sim = if artist_hit && pages_close {
        0.55
    } else {
        0.62
    };
    if eval.similarity >= min_sim {
        return (16.0 + 28.0 * eval.similarity).clamp(16.0, 42.0);
    }
    0.0
}

fn matches_any_artist(cand: &FetchedMetadata, local_artists: &[String]) -> bool {
    if local_artists.is_empty() {
        return false;
    }
    let title_en_low = fold_hanzi_variants(&cand.title.to_ascii_lowercase());
    let title_jp_low = fold_hanzi_variants(&cand.title_jp.to_ascii_lowercase());

    let expanded = normalize_artists(local_artists);
    for raw in &expanded {
        if single_artist_matches(cand, raw, &title_en_low, &title_jp_low) {
            return true;
        }
        for romaji in kana_to_romaji_variants(raw) {
            if single_artist_matches(cand, &romaji, &title_en_low, &title_jp_low) {
                return true;
            }
        }
    }
    false
}

fn single_artist_matches(
    cand: &FetchedMetadata,
    artist: &str,
    title_en_low: &str,
    title_jp_low: &str,
) -> bool {
    let low = fold_hanzi_variants(&artist.trim().to_ascii_lowercase());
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
}
