//! Local search-engine fuzzy re-ranker (character 2-gram / 3-gram + pool IDF weighting),
//! Hanzi variant folding, noise-term downweighting, and strict volume-conflict guards.

use super::{FetchedMetadata, MatchContext};
use crate::metadata::filename_parser::{is_cjk, normalize_title};
use std::collections::{HashMap, HashSet};

const NOISE_PHRASES: &[&str] = &[
    "中国翻訳",
    "中国翻译",
    "中國翻譯",
    "個人漢化",
    "个人汉化",
    "個人重嵌",
    "个人重嵌",
    "無修正",
    "无修正",
    "修正版",
    "漢化",
    "汉化",
    "無修",
    "无修",
    "無碼",
    "无码",
    "全彩",
    "dl版",
    "digital",
    "chinese",
    "translated",
    "decensored",
    "uncensored",
    "english",
    "japanese",
    "korean",
    "ongoing",
    "repack",
    "full color",
];

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum VolumeRelation {
    Match,
    Neutral,
    Conflict,
}

#[derive(Debug, Clone, Copy, Default)]
pub(crate) struct TitleEvaluation {
    pub(crate) exact_match: bool,
    pub(crate) strong_match: bool,
    pub(crate) similarity: f32,
    pub(crate) volume_conflict: bool,
}

/// Pool-wide inverse document frequency index built over recalled candidates so
/// high-frequency boilerplate / series-wide terms are automatically downweighted
/// while rare discriminative title terms carry higher weight.
pub(crate) struct PoolIdfIndex {
    pool_size: usize,
    doc_freq: HashMap<String, usize>,
}

impl PoolIdfIndex {
    pub(crate) fn empty() -> Self {
        Self {
            pool_size: 0,
            doc_freq: HashMap::new(),
        }
    }

    pub(crate) fn from_candidates(candidates: &[FetchedMetadata]) -> Self {
        let mut doc_freq: HashMap<String, usize> = HashMap::new();
        for cand in candidates {
            let mut seen_in_doc: HashSet<String> = HashSet::new();
            for raw in [&cand.title, &cand.title_jp] {
                if raw.trim().is_empty() {
                    continue;
                }
                for piece in split_bilingual_pieces(raw) {
                    let norm = canonical_title_norm(piece);
                    if norm.is_empty() {
                        continue;
                    }
                    for feat in extract_weighted_features(&norm).into_keys() {
                        seen_in_doc.insert(feat);
                    }
                }
            }
            for feat in seen_in_doc {
                *doc_freq.entry(feat).or_insert(0) += 1;
            }
        }
        Self {
            pool_size: candidates.len(),
            doc_freq,
        }
    }

    fn idf(&self, feature: &str) -> f32 {
        if self.pool_size <= 1 {
            return 1.0;
        }
        let df = self.doc_freq.get(feature).copied().unwrap_or(0) as f32;
        (((self.pool_size as f32) + 1.5) / (df + 0.5)).ln() + 1.0
    }
}

/// Fold Traditional Chinese / Simplified Chinese / Japanese Shinjitai Kanji variants into
/// canonical comparison characters so `絕頂` matches `絶頂`, `漢化` matches `汉化`, etc.
pub(crate) fn fold_hanzi_variants(s: &str) -> String {
    s.chars().map(fold_hanzi_char).collect()
}

/// Canonicalize a raw title piece for matching and N-gram indexing:
/// strip outer/trailing brackets, strip metadata noise tokens and censorship placeholders,
/// normalize fullwidth -> halfwidth lowercase, and fold Hanzi variants.
pub(crate) fn canonical_title_norm(raw: &str) -> String {
    let stripped = strip_noise_and_censor(raw);
    fold_hanzi_variants(&normalize_title(&stripped))
}

/// Evaluate a candidate against one or more normalized local titles (e.g. primary title +
/// raw filename title) using exact match, digit-boundary containment, volume guards, and
/// pool-IDF weighted character 2-gram / 3-gram fuzzy similarity.
pub(crate) fn evaluate_candidate_titles(
    cand: &FetchedMetadata,
    local_norms: &[String],
    idf: &PoolIdfIndex,
) -> TitleEvaluation {
    let mut best = TitleEvaluation::default();
    let mut any_conflict = false;

    for local_raw in local_norms {
        let local_folded = fold_hanzi_variants(local_raw);
        if local_folded.is_empty() {
            continue;
        }
        let eval = evaluate_against_single_local(cand, &local_folded, idf);
        if eval.volume_conflict {
            any_conflict = true;
        }
        if eval.exact_match {
            return eval;
        }
        if eval.similarity > best.similarity
            || (eval.strong_match && !best.strong_match && eval.similarity >= best.similarity)
        {
            best = eval;
        }
    }

    if best.similarity < 0.01 && any_conflict {
        best.volume_conflict = true;
    }
    best
}

fn evaluate_against_single_local(
    cand: &FetchedMetadata,
    local_folded: &str,
    idf: &PoolIdfIndex,
) -> TitleEvaluation {
    let local_chars = local_folded.chars().count();
    let local_feats = extract_weighted_features(local_folded);
    let mut best = TitleEvaluation::default();
    let mut any_conflict = false;

    for raw in [&cand.title, &cand.title_jp] {
        if raw.trim().is_empty() {
            continue;
        }
        for piece in split_bilingual_pieces(raw) {
            let eval = evaluate_title_piece(piece, local_folded, local_chars, &local_feats, idf);
            if eval.volume_conflict {
                any_conflict = true;
            }
            if eval.exact_match {
                return eval;
            }
            if eval.similarity > best.similarity
                || (eval.strong_match && !best.strong_match && eval.similarity >= best.similarity)
            {
                best = eval;
            }
        }
    }

    if best.similarity < 0.01 && any_conflict {
        best.volume_conflict = true;
    }
    best
}

pub(crate) fn evaluate_title_piece(
    piece: &str,
    local_folded: &str,
    local_chars: usize,
    local_feats: &HashMap<String, f32>,
    idf: &PoolIdfIndex,
) -> TitleEvaluation {
    let norm = canonical_title_norm(piece);
    if norm.is_empty() {
        return TitleEvaluation::default();
    }

    if norm == local_folded {
        return TitleEvaluation {
            exact_match: true,
            strong_match: true,
            similarity: 1.0,
            volume_conflict: false,
        };
    }

    // Volume-1 equivalence: `彼女催眠1` matches `彼女催眠` (volume 1 often omits `1` on nhentai).
    if is_volume_one_equivalent(local_folded, &norm) {
        return TitleEvaluation {
            exact_match: true,
            strong_match: true,
            similarity: 1.0,
            volume_conflict: false,
        };
    }

    let vol_rel = check_volume_relation(local_folded, &norm);
    if vol_rel == VolumeRelation::Conflict {
        let base_sim = base_stem_similarity(local_folded, &norm);
        return TitleEvaluation {
            exact_match: false,
            strong_match: false,
            similarity: 0.0,
            volume_conflict: base_sim >= 0.45,
        };
    }

    let cand_chars = norm.chars().count();
    let min_len = local_chars.min(cand_chars);
    let max_len = local_chars.max(cand_chars);

    let cand_feats = extract_weighted_features(&norm);
    let fuzzy_sim = weighted_feature_similarity(local_feats, &cand_feats, idf);

    if min_len >= 3
        && (min_len * 2 >= max_len || min_len >= 6)
        && (contains_at_digit_boundary(&norm, local_folded)
            || contains_at_digit_boundary(local_folded, &norm))
    {
        let ratio = (min_len as f32) / (max_len.max(1) as f32);
        let sim = fuzzy_sim.max(0.70 + 0.25 * ratio).min(0.96);
        return TitleEvaluation {
            exact_match: false,
            strong_match: true,
            similarity: sim,
            volume_conflict: false,
        };
    }

    let strong = min_len >= 5 && fuzzy_sim >= 0.62;
    TitleEvaluation {
        exact_match: false,
        strong_match: strong,
        similarity: if min_len >= 3 { fuzzy_sim } else { 0.0 },
        volume_conflict: false,
    }
}

/// Check trailing volume alignment between two normalized titles.
/// Treats `None <-> 1` as equivalent, detects `None <-> >=2` and `a != b` as conflicts,
/// and avoids false conflicts when the shorter title ends with a volume number followed
/// by a non-digit subtitle in the longer title (e.g. `東方陵辱29` vs `東方陵辱29でっち上げ...`).
pub(crate) fn check_volume_relation(local_norm: &str, cand_norm: &str) -> VolumeRelation {
    let local_vol = extract_trailing_volume(local_norm);
    let cand_vol = extract_trailing_volume(cand_norm);

    match (local_vol, cand_vol) {
        (Some(a), Some(b)) if a == b => VolumeRelation::Match,
        (Some(_), Some(_)) => VolumeRelation::Conflict,
        (None, Some(1)) | (Some(1), None) => VolumeRelation::Match,
        (Some(v), None) if v >= 2 => {
            if is_volume_prefixed_subtitle(local_norm, cand_norm) {
                VolumeRelation::Match
            } else {
                VolumeRelation::Conflict
            }
        }
        (None, Some(v)) if v >= 2 => {
            if is_volume_prefixed_subtitle(cand_norm, local_norm) {
                VolumeRelation::Match
            } else {
                VolumeRelation::Conflict
            }
        }
        _ => VolumeRelation::Neutral,
    }
}

fn is_volume_prefixed_subtitle(vol_title: &str, longer_title: &str) -> bool {
    let Some(rest) = longer_title.strip_prefix(vol_title) else {
        return false;
    };
    rest.chars().next().is_some_and(|c| !c.is_ascii_digit())
}

pub(crate) fn is_volume_one_equivalent(a: &str, b: &str) -> bool {
    (extract_trailing_volume(a) == Some(1) && strip_trailing_digits(a) == b)
        || (extract_trailing_volume(b) == Some(1) && strip_trailing_digits(b) == a)
}

fn extract_trailing_volume(norm: &str) -> Option<u32> {
    let digits = trailing_ascii_digits(norm);
    if !digits.is_empty() {
        return parse_volume_number(digits);
    }
    // Also recognize explicit Japanese counters like `第4巻`, `第2話`, `第3集`, `第2部`
    let trimmed = norm.trim_end_matches(['巻', '卷', '話', '话', '集', '部', '編', '编']);
    if trimmed.len() < norm.len() {
        let inner_digits = trailing_ascii_digits(trimmed);
        if !inner_digits.is_empty() {
            return parse_volume_number(inner_digits);
        }
    }
    None
}

fn parse_volume_number(digits: &str) -> Option<u32> {
    let val = digits.parse::<u32>().ok()?;
    if val == 0 || val > 999 || (1900..=2099).contains(&val) {
        None
    } else {
        Some(val)
    }
}

fn strip_trailing_digits(s: &str) -> &str {
    let digits_len = trailing_ascii_digits(s).len();
    let cut = s.len().saturating_sub(digits_len);
    s.get(..cut).unwrap_or(s)
}

fn base_stem_similarity(a: &str, b: &str) -> f32 {
    let sa = strip_trailing_digits(a);
    let sb = strip_trailing_digits(b);
    if sa.is_empty() || sb.is_empty() {
        return 0.0;
    }
    if sa == sb {
        return 1.0;
    }
    let fa = extract_weighted_features(sa);
    let fb = extract_weighted_features(sb);
    weighted_feature_similarity(&fa, &fb, &PoolIdfIndex::empty())
}

/// Extract weighted character 2-grams, 3-grams, and word/CJK chunk tokens.
pub(crate) fn extract_weighted_features(norm: &str) -> HashMap<String, f32> {
    let chars: Vec<char> = norm.chars().collect();
    let mut feats: HashMap<String, f32> = HashMap::new();
    if chars.is_empty() {
        return feats;
    }
    if chars.len() <= 2 {
        feats.insert(format!("w:{norm}"), 1.5);
        return feats;
    }

    for pair in chars.windows(2) {
        let mut key = String::with_capacity(10);
        key.push_str("b:");
        key.push(pair[0]);
        key.push(pair[1]);
        *feats.entry(key).or_insert(0.0) += 1.0;
    }

    for tri in chars.windows(3) {
        let mut key = String::with_capacity(14);
        key.push_str("t:");
        key.push(tri[0]);
        key.push(tri[1]);
        key.push(tri[2]);
        *feats.entry(key).or_insert(0.0) += 1.4;
    }

    // Add contiguous ASCII word / digit / CJK chunk tokens for stronger exact-term alignment.
    let mut chunk = String::new();
    let mut prev_kind: u8 = 0;
    for ch in chars {
        let kind = if ch.is_ascii_alphabetic() {
            1
        } else if ch.is_ascii_digit() {
            2
        } else if is_cjk(ch) {
            3
        } else {
            0
        };
        if kind != prev_kind {
            flush_chunk_token(&mut chunk, &mut feats);
            prev_kind = kind;
        }
        if kind != 0 {
            chunk.push(ch);
        }
    }
    flush_chunk_token(&mut chunk, &mut feats);
    feats
}

fn flush_chunk_token(chunk: &mut String, feats: &mut HashMap<String, f32>) {
    let char_len = chunk.chars().count();
    if (2..=12).contains(&char_len) {
        let key = format!("w:{chunk}");
        *feats.entry(key).or_insert(0.0) += 1.5;
    }
    chunk.clear();
}

pub(crate) fn weighted_feature_similarity(
    local_feats: &HashMap<String, f32>,
    cand_feats: &HashMap<String, f32>,
    idf: &PoolIdfIndex,
) -> f32 {
    if local_feats.is_empty() || cand_feats.is_empty() {
        return 0.0;
    }

    let mut local_total = 0.0f32;
    let mut inter = 0.0f32;
    for (feat, &lw) in local_feats {
        let w_idf = idf.idf(feat);
        local_total += lw * w_idf;
        if let Some(&cw) = cand_feats.get(feat) {
            inter += lw.min(cw) * w_idf;
        }
    }

    let mut cand_total = 0.0f32;
    for (feat, &cw) in cand_feats {
        cand_total += cw * idf.idf(feat);
    }

    let denom = local_total + cand_total;
    if denom <= f32::EPSILON {
        return 0.0;
    }
    ((2.0 * inter) / denom).clamp(0.0, 1.0)
}

/// Checks substring containment while refusing partial numeric token matches
/// (e.g. prevents `東方陵辱4` from falsely matching `東方陵辱42`).
pub(crate) fn contains_at_digit_boundary(haystack: &str, needle: &str) -> bool {
    if needle.is_empty() || needle.len() > haystack.len() {
        return false;
    }
    let needle_starts_digit = needle.as_bytes().first().is_some_and(u8::is_ascii_digit);
    let needle_ends_digit = needle.as_bytes().last().is_some_and(u8::is_ascii_digit);
    let bytes = haystack.as_bytes();

    let mut offset = 0usize;
    while let Some(rel) = haystack.get(offset..).and_then(|s| s.find(needle)) {
        let start = offset + rel;
        let end = start + needle.len();
        let left_bad = needle_starts_digit
            && start > 0
            && bytes.get(start - 1).is_some_and(u8::is_ascii_digit);
        let right_bad = needle_ends_digit
            && end < bytes.len()
            && bytes.get(end).is_some_and(u8::is_ascii_digit);
        if !left_bad && !right_bad {
            return true;
        }
        let step = haystack
            .get(start..)
            .and_then(|s| s.chars().next())
            .map_or(1, char::len_utf8);
        offset = start + step;
    }
    false
}

/// Continuous page-count proximity score (`-15.0 ..= 24.0`).
pub(crate) fn continuous_page_score(local_pages: u32, cand_pages: u32) -> f32 {
    if local_pages == 0 || cand_pages == 0 {
        return 0.0;
    }
    let diff = local_pages.abs_diff(cand_pages);
    match diff {
        0 => 24.0,
        1 => 21.0,
        2 => 18.0,
        3 => 15.0,
        4 => 11.0,
        5 => 8.0,
        6..=10 => (6.0 - ((diff - 6) as f32) * 1.1).max(1.0),
        11..=15 => 0.0,
        _ => {
            let excess = (diff - 15).min(20) as f32;
            -(5.0 + excess * 0.5).min(15.0)
        }
    }
}

pub(crate) fn split_bilingual_pieces(raw: &str) -> Vec<&str> {
    let mut out = vec![raw];
    for sep in ['|', '｜', '～', '~', '―', '─'] {
        if raw.contains(sep) {
            out.extend(raw.split(sep));
        }
    }
    out
}

pub(crate) fn trailing_ascii_digits(s: &str) -> &str {
    let bytes = s.as_bytes();
    let mut start = bytes.len();
    while start > 0 && bytes.get(start - 1).is_some_and(u8::is_ascii_digit) {
        start -= 1;
    }
    s.get(start..).unwrap_or("")
}

fn strip_noise_and_censor(raw: &str) -> String {
    let mut cleaned: String = raw
        .chars()
        .filter(|&c| {
            !matches!(
                c,
                '○' | '〇' | '●' | '◯' | '◎' | '×' | '✕' | '✖' | '＊' | '*'
            )
        })
        .collect();
    for phrase in NOISE_PHRASES {
        if cleaned.to_ascii_lowercase().contains(phrase) {
            cleaned = remove_case_insensitive(&cleaned, phrase);
        }
    }
    cleaned
}

fn remove_case_insensitive(text: &str, needle_lower: &str) -> String {
    if !needle_lower.is_ascii() {
        return text.replace(needle_lower, " ");
    }
    let lower = text.to_ascii_lowercase();
    let mut out = String::with_capacity(text.len());
    let mut cursor = 0usize;
    while let Some(rel) = lower.get(cursor..).and_then(|s| s.find(needle_lower)) {
        let hit = cursor + rel;
        if let Some(seg) = text.get(cursor..hit) {
            out.push_str(seg);
        }
        out.push(' ');
        cursor = hit + needle_lower.len();
    }
    if let Some(tail) = text.get(cursor..) {
        out.push_str(tail);
    }
    out
}

/// Re-rank a recalled candidate pool using pool-IDF weighted fuzzy N-grams, volume conflict
/// guards, continuous page proximity, artist alignment, and Hanzi/language preference while
/// preserving strict total ordering.
pub fn rerank_candidates(
    candidates: &mut [FetchedMetadata],
    ctx: &MatchContext<'_>,
    extra_local_titles: &[String],
) {
    if candidates.is_empty() {
        return;
    }
    let idf = PoolIdfIndex::from_candidates(candidates);
    let mut local_norms = Vec::with_capacity(1 + extra_local_titles.len());
    if !ctx.local_title_norm.is_empty() {
        local_norms.push(ctx.local_title_norm.to_string());
    }
    for extra in extra_local_titles {
        let norm = canonical_title_norm(extra);
        if !norm.is_empty() && !local_norms.iter().any(|n| n == &norm) {
            local_norms.push(norm);
        }
    }

    for cand in candidates.iter_mut() {
        let rescored = super::scoring::score_candidate_with_idf(cand, ctx, &local_norms, &idf);
        if cand.visual_verified {
            cand.confidence = cand.confidence.max(rescored);
        } else {
            cand.confidence = rescored;
        }
    }
    super::scoring::sort_candidates_prefer_hanzi(candidates, ctx.local_lang);
}

pub(crate) fn fold_hanzi_char(c: char) -> char {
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
        '姦' => '奸',
        '獸' | '獣' => '兽',
        '觸' | '触' => '触',
        '視' | '视' => '视',
        '藥' | '薬' => '药',
        '覺' | '覚' => '觉',
        '賣' | '売' => '卖',
        '買' => '买',
        other => other,
    }
}
