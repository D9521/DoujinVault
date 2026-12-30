//! Confidence scoring for fetched metadata candidates against local books,
//! with Hanzi (漢字) title priority, CJK variant folding, digit-boundary volume guards,
//! and perceptual cover visual-verification scoring.

use super::{FetchedMetadata, MatchContext};
use crate::metadata::filename_parser::normalize_title;
use crate::model::TagNamespace;
use std::collections::HashMap;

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
/// confidence wins while close matches (`<= 4` pts apart) prefer Hanzi titles (`漢字`)
/// and matching/Chinese editions without ever violating strict weak ordering.
pub fn sort_candidates_prefer_hanzi(list: &mut [FetchedMetadata], local_lang: &str) {
    list.sort_by_key(|cand| {
        let has_hanzi = candidate_has_hanzi(cand);
        let lang_rank = language_priority_rank(&cand.language_badge, local_lang);
        let bonus = u16::from(if has_hanzi { 4u8 } else { 0u8 })
            + u16::from(match lang_rank {
                3 => 2u8,
                2 => 1u8,
                _ => 0u8,
            });
        let effective_score = u16::from(cand.confidence) + bonus;
        std::cmp::Reverse((effective_score, has_hanzi, lang_rank, cand.confidence))
    });
}

fn language_priority_rank(cand_lang: &str, local_lang: &str) -> u8 {
    if !local_lang.is_empty() && cand_lang == local_lang {
        return 3;
    }
    match cand_lang {
        "中" => 2,
        "日" => 1,
        _ => 0,
    }
}

/// Score a visually cover-verified candidate (`80..=100`), bypassing the text-only cap
/// while still prioritizing Hanzi titles, matching page counts, and Chinese/matching editions.
pub(crate) fn score_visual_verified(
    cand: &FetchedMetadata,
    visual_similarity: u8,
    local_pages: u32,
    local_lang: &str,
) -> u8 {
    let mut score: i32 = 78 + i32::from(visual_similarity.saturating_sub(74) / 3);
    if local_pages > 0 && cand.page_count > 0 {
        score += match local_pages.abs_diff(cand.page_count) {
            0 => 8,
            1..=2 => 6,
            3..=5 => 3,
            12.. => -4,
            _ => 0,
        };
    }
    if candidate_has_hanzi(cand) {
        score += 6;
    }
    if !local_lang.is_empty() && cand.language_badge == local_lang {
        score += 4;
    } else if cand.language_badge == "中" {
        score += 3;
    }
    score.clamp(80, 100) as u8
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
/// Hanzi title priority, CJK variant folding, digit-boundary volume guards, and language tie-breaking.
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
            0 => 14,
            1..=2 => 11,
            3..=5 => 7,
            6..=10 => 3,
            21.. => -3,
            _ => 0,
        };
    }
    if candidate_has_hanzi(cand) {
        score += 5;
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
            0 => 24,
            1..=3 => 17,
            4..=6 => 8,
            16.. => -15,
            _ => 0,
        };
    }
    if artist_hit {
        score += 20;
    }
    if candidate_has_hanzi(cand) {
        score += 5;
    }
    if !ctx.local_lang.is_empty() && cand.language_badge == ctx.local_lang {
        score += 6;
    } else if ctx.local_lang.is_empty() && cand.language_badge == "中" {
        score += 3;
    }
    // Hard false-positive guard: without SHA-1, visual cover match, or title match,
    // cap below auto-accept (55).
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
    let local_folded = fold_hanzi_variants(local_title_norm);
    let mut best = 0u8;
    let local_chars = local_folded.chars().count();
    let local_tail_digit = trailing_ascii_digits(&local_folded);

    for raw in [&cand.title, &cand.title_jp] {
        if raw.trim().is_empty() {
            continue;
        }
        for piece in split_bilingual_pieces(raw) {
            let strength = score_title_piece(piece, &local_folded, local_chars, local_tail_digit);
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
    local_folded: &str,
    local_chars: usize,
    local_tail_digit: &str,
) -> u8 {
    let norm = fold_hanzi_variants(&normalize_title(piece));
    if norm.is_empty() {
        return 0;
    }
    if norm == local_folded {
        return 2;
    }
    // Volume-1 equivalence: `彼女催眠1` matches `彼女催眠` (volume 1 often omits `1` on nhentai).
    if local_tail_digit == "1" && local_folded.strip_suffix('1') == Some(norm.as_str()) {
        return 2;
    }
    let cand_tail_digit = trailing_ascii_digits(&norm);
    if cand_tail_digit == "1" && norm.strip_suffix('1') == Some(local_folded) {
        return 2;
    }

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
        && (contains_at_digit_boundary(&norm, local_folded)
            || contains_at_digit_boundary(local_folded, &norm))
    {
        return 1;
    }
    if min_len >= 6 && dice_char_bigram_similarity(local_folded, &norm) >= 0.78 {
        return 1;
    }
    0
}

/// Checks substring containment while refusing partial numeric token matches
/// (e.g. prevents `東方陵辱4` from falsely matching `東方陵辱42`).
fn contains_at_digit_boundary(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    let needle_starts_digit = needle.as_bytes().first().is_some_and(u8::is_ascii_digit);
    let needle_ends_digit = needle.as_bytes().last().is_some_and(u8::is_ascii_digit);
    let bytes = haystack.as_bytes();

    let mut offset = 0usize;
    while let Some(rel) = haystack[offset..].find(needle) {
        let start = offset + rel;
        let end = start + needle.len();
        let left_bad = needle_starts_digit && start > 0 && bytes[start - 1].is_ascii_digit();
        let right_bad = needle_ends_digit && end < bytes.len() && bytes[end].is_ascii_digit();
        if !left_bad && !right_bad {
            return true;
        }
        offset = start + haystack[start..].chars().next().map_or(1, char::len_utf8);
    }
    false
}

/// Fold common Traditional Chinese / Simplified Chinese / Japanese Shinjitai Kanji variants
/// into canonical comparison characters so `絕頂` matches `絶頂`, `漢化` matches `汉化`, etc.
fn fold_hanzi_variants(s: &str) -> String {
    s.chars().map(fold_hanzi_char).collect()
}

fn fold_hanzi_char(c: char) -> char {
    match c {
        '絕' | '絶' => '绝',
        '國' | '国' => '国',
        '漢' => '汉',
        '體' | '体' => '体',
        '學' | '学' => '学',
        '愛' => '爱',
        '惡' | '悪' => '恶',
        '墮' | '堕' => '堕',
        '發' | '発' => '发',
        '變' | '変' => '变',
        '實' | '実' => '实',
        '戰' | '戦' => '战',
        '總' | '総' => '总',
        '氣' | '気' => '气',
        '樂' | '楽' => '乐',
        '邊' | '辺' => '边',
        '雙' | '双' => '双',
        '點' | '点' => '点',
        '畫' | '画' => '画',
        '關' | '関' => '关',
        '開' => '开',
        '會' | '会' => '会',
        '廣' | '広' => '广',
        '萬' | '万' => '万',
        '龍' | '竜' => '龙',
        '櫻' | '桜' => '樱',
        '澤' | '沢' => '泽',
        '黒' => '黑',
        '姫' => '姬',
        '嬢' => '娘',
        '姉' => '姊',
        '戀' | '恋' => '恋',
        '處' | '処' => '处',
        '滿' | '満' => '满',
        '亂' | '乱' => '乱',
        '譯' | '訳' => '译',
        '圖' | '図' => '图',
        '壓' | '圧' => '压',
        '壞' | '壊' => '坏',
        '號' | '号' => '号',
        '夢' => '梦',
        '無' => '无',
        '與' | '与' => '与',
        '為' | '爲' => '为',
        '從' | '従' => '从',
        '來' | '来' => '来',
        '時' => '时',
        '對' | '対' => '对',
        '說' => '说',
        '裡' | '裏' => '里',
        '這' => '这',
        '還' => '还',
        '沒' => '没',
        '東' => '东',
        '長' => '长',
        '風' => '风',
        '馬' => '马',
        '鳥' => '鸟',
        '魚' => '鱼',
        '黃' => '黄',
        '經' | '経' => '经',
        '當' | '当' => '当',
        '團' | '団' => '团',
        '傳' | '伝' => '传',
        '轉' | '転' => '转',
        '聲' | '声' => '声',
        '顏' | '顔' => '颜',
        '頭' => '头',
        '頁' => '页',
        '靈' | '霊' => '灵',
        '緊' => '紧',
        '縛' => '缚',
        '監' => '监',
        '催' => '催',
        '眠' => '眠',
        '姦' => '奸',
        '獸' | '獣' => '兽',
        '觸' | '触' => '触',
        other => other,
    }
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
    let title_en_low = fold_hanzi_variants(&cand.title.to_ascii_lowercase());
    let title_jp_low = fold_hanzi_variants(&cand.title_jp.to_ascii_lowercase());

    local_artists.iter().any(|la| {
        let low = fold_hanzi_variants(&la.trim().to_ascii_lowercase());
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
