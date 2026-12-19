//! Tier 2 smart multi-source metadata engine (`ureq`, zero `tokio`).
//!
//! Supported sources:
//! 1. **nhentai API v2** (`/api/v2/search` + `/api/v2/galleries/{id}` hydration) with official
//!    user API Key (`Authorization: Key <key>`), smart title cleaning, full page-1 candidate
//!    scoring (25 items), and cancel-aware exponential backoff on 429/transient errors.
//! 2. **E-Hentai Public API** (built-in fallback): exact cover SHA-1 hash search
//!    (`?f_shash=...&fs_exp=on&f_sh=on`) with high-confidence hash scoring + title search
//!    (`?f_search=...&f_sh=on&f_cats=0`) + batched `api.e-hentai.org/api.php` (`gdata`, up to 25).
//! 3. **User-Defined Third-Party Sources**: configurable URL templates (`{query}`, `{sha1}`)
//!    with optional API key supporting nhentai-like, E-Hentai-like, or generic JSON responses.

use crate::error::MetadataError;
use crate::metadata::filename_parser::{
    extract_title_preserving_inner_brackets, normalize_title,
};
use crate::metadata::proxy::build_agent_config;
use crate::model::{
    BatchIntervalPreset, CustomMetadataSource, ProxyMode, TagInput, TagNamespace,
};
use serde::Deserialize;
use std::collections::{HashMap, HashSet};
use std::sync::Mutex;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const NHENTAI_MIN_INTERVAL: Duration = Duration::from_millis(1500);
const EH_WEB_MIN_INTERVAL: Duration = Duration::from_millis(1200);
const EH_API_MIN_INTERVAL: Duration = Duration::from_millis(900);
const CUSTOM_MIN_INTERVAL: Duration = Duration::from_millis(900);

const HTTP_TIMEOUT: Duration = Duration::from_secs(15);
const PROBE_TIMEOUT: Duration = Duration::from_secs(8);
const BACKOFF_SCHEDULE_SECS: [u64; 2] = [10, 25];
const EH_GDATA_MAX_BATCH: usize = 25;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
enum RateHost {
    Nhentai,
    EHentaiWeb,
    EHentaiApi,
    Custom,
}

impl RateHost {
    fn min_interval(self, preset: BatchIntervalPreset) -> Duration {
        let base_ms = match self {
            Self::Nhentai => NHENTAI_MIN_INTERVAL.as_millis() as u64,
            Self::EHentaiWeb => EH_WEB_MIN_INTERVAL.as_millis() as u64,
            Self::EHentaiApi => EH_API_MIN_INTERVAL.as_millis() as u64,
            Self::Custom => CUSTOM_MIN_INTERVAL.as_millis() as u64,
        };
        Duration::from_millis(preset.scale_millis(base_ms))
    }
}

static LAST_HOST_REQUEST_AT: Mutex<Option<HashMap<RateHost, Instant>>> = Mutex::new(None);

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OnlineFetchConfig {
    pub nhentai_api_key: Option<String>,
    pub proxy_mode: ProxyMode,
    pub proxy_url: Option<String>,
    pub interval_preset: BatchIntervalPreset,
}

impl OnlineFetchConfig {
    pub fn from_settings(api_key: &str, proxy_mode: ProxyMode, proxy: &str) -> Self {
        Self::from_settings_with_interval(
            api_key,
            proxy_mode,
            proxy,
            BatchIntervalPreset::Standard,
        )
    }

    pub fn from_settings_with_interval(
        api_key: &str,
        proxy_mode: ProxyMode,
        proxy: &str,
        interval_preset: BatchIntervalPreset,
    ) -> Self {
        Self {
            nhentai_api_key: (!api_key.trim().is_empty()).then(|| api_key.trim().to_string()),
            proxy_mode,
            proxy_url: (!proxy.trim().is_empty()).then(|| proxy.trim().to_string()),
            interval_preset,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnlineReference {
    Nhentai { id: u64 },
    EHentai { gid: u64, token: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedMetadata {
    pub title: String,
    pub title_jp: String,
    pub page_count: u32,
    pub cover_url: String,
    pub source_url: String,
    pub source_name: String,
    pub language_badge: String,
    pub confidence: u8,
    pub tags: Vec<TagInput>,
}

#[derive(Debug, Clone, Copy)]
pub struct MatchContext<'a> {
    pub local_title_norm: &'a str,
    pub local_pages: u32,
    pub local_artists: &'a [String],
    pub local_lang: &'a str,
    pub hash_matched: bool,
}

#[derive(Debug, Clone, Default)]
pub struct EhLinkLookup {
    pub pairs: Vec<(u64, String)>,
    pub hash_matched: bool,
}

/// Self-learned Japanese -> Romaji artist/group alias dictionary built from already-matched
/// books in the user's library (used to build accurate `artist:"..." pages:>=X pages:<=Y`
/// fallback queries on nhentai v2 when CJK full-text search fails).
#[derive(Debug, Clone, Default)]
pub struct ArtistAliasMap {
    pub artist_aliases: HashMap<String, Vec<String>>,
    pub group_aliases: HashMap<String, Vec<String>>,
}

impl ArtistAliasMap {
    pub fn resolve_romaji_artists(&self, local_names: &[String]) -> Vec<String> {
        let mut out = Vec::new();
        for name in local_names {
            let key = name.trim().to_ascii_lowercase();
            if key.is_empty() {
                continue;
            }
            if let Some(list) = self.artist_aliases.get(&key) {
                for alias in list {
                    if !out.iter().any(|e: &String| e.eq_ignore_ascii_case(alias)) {
                        out.push(alias.clone());
                    }
                }
            }
        }
        // Also include directly-ASCII local names (e.g. `haison`, `kozi`, `betterplace`)
        for name in local_names {
            let trimmed = name.trim();
            if trimmed.len() >= 2
                && trimmed.is_ascii()
                && !trimmed.chars().all(|c| c.is_ascii_digit() || c == '.' || c == '-')
                && !out.iter().any(|e| e.eq_ignore_ascii_case(trimmed))
            {
                out.push(trimmed.to_ascii_lowercase());
            }
        }
        out
    }

    pub fn resolve_romaji_groups(&self, local_names: &[String]) -> Vec<String> {
        let mut out = Vec::new();
        for name in local_names {
            let key = name.trim().to_ascii_lowercase();
            if key.is_empty() {
                continue;
            }
            if let Some(list) = self.group_aliases.get(&key) {
                for alias in list {
                    if !out.iter().any(|e: &String| e.eq_ignore_ascii_case(alias)) {
                        out.push(alias.clone());
                    }
                }
            }
        }
        out
    }

    pub fn expand_artists(&self, local_names: &[String]) -> Vec<String> {
        let mut out: Vec<String> = local_names.to_vec();
        for extra in self
            .resolve_romaji_artists(local_names)
            .into_iter()
            .chain(self.resolve_romaji_groups(local_names))
        {
            if !out.iter().any(|e| e.eq_ignore_ascii_case(&extra)) {
                out.push(extra);
            }
        }
        out
    }
}

/// Returns `true` when an error is caused by invalid local proxy configuration and cannot succeed
/// for any remaining book in a batch run.
pub fn is_config_fatal_error(err: &MetadataError) -> bool {
    let msg = err.to_string();
    msg.contains("代理格式錯誤")
        || msg.contains("自訂代理網址格式錯誤")
        || msg.contains("已選擇「自訂代理」")
}

/// Extract `#123456` gallery ID display string from a nhentai source URL.
pub fn extract_nhentai_id(source_url: &str) -> Option<String> {
    let low = source_url.to_ascii_lowercase();
    if !low.contains("nhentai") {
        return None;
    }
    let pos = low.find("/g/")?;
    let rest = &source_url[pos + 3..];
    let digits = rest.split('/').next()?;
    if !digits.is_empty() && digits.chars().all(|c| c.is_ascii_digit()) {
        Some(digits.to_string())
    } else {
        None
    }
}

/// Format user-supplied API key into an `Authorization` header value.
pub fn format_auth_header(raw_key: &str) -> String {
    let trimmed = raw_key.trim();
    let low = trimmed.to_ascii_lowercase();
    if low.starts_with("key ") || low.starts_with("bearer ") || low.starts_with("token ") {
        trimmed.to_string()
    } else {
        format!("Key {trimmed}")
    }
}

/// Parse a user-pasted nhentai 6-digit code, nhentai URL, or E-Hentai/ExHentai URL.
pub fn parse_online_reference(input: &str) -> Result<OnlineReference, MetadataError> {
    let trimmed = input.trim();
    if trimmed.is_empty() {
        return Err(MetadataError::InvalidReference("輸入不可為空".to_string()));
    }

    let digits = trimmed.trim_start_matches('#');
    if !digits.is_empty() && digits.len() <= 8 && digits.chars().all(|c| c.is_ascii_digit()) {
        let id = digits
            .parse::<u64>()
            .map_err(|_| MetadataError::InvalidReference(trimmed.to_string()))?;
        return Ok(OnlineReference::Nhentai { id });
    }

    let low = trimmed.to_ascii_lowercase();
    if low.contains("nhentai")
        && let Some(pos) = low.find("/g/")
    {
        let rest = &trimmed[pos + 3..];
        let id_part = rest.split('/').next().unwrap_or("");
        if let Ok(id) = id_part.parse::<u64>() {
            return Ok(OnlineReference::Nhentai { id });
        }
    }

    if (low.contains("e-hentai.org") || low.contains("exhentai.org"))
        && let Some(pos) = low.find("/g/")
    {
        let rest = &trimmed[pos + 3..];
        let mut parts = rest.split('/').filter(|s| !s.is_empty());
        if let (Some(gid_s), Some(token_s)) = (parts.next(), parts.next())
            && let Ok(gid) = gid_s.parse::<u64>()
            && token_s.len() >= 8
            && token_s.chars().all(|c| c.is_ascii_hexdigit())
        {
            return Ok(OnlineReference::EHentai {
                gid,
                token: token_s.to_ascii_lowercase(),
            });
        }
    }

    Err(MetadataError::InvalidReference(format!(
        "無法識別的網址或代碼：{trimmed}"
    )))
}

/// Build prioritized search queries while preserving meaningful in-title brackets
/// (such as `推しの【センシティブな】本。`), handling bilingual separators (`|`, `｜`, ` - `, ` _ `),
/// and adding series-stem and artist/circle fallbacks.
pub fn build_smart_queries(title: &str, artists: &[String]) -> Vec<String> {
    let (core, secondary_half) = split_and_clean_search_title(title);
    let primary_artist = artists
        .first()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());
    let secondary_artist = artists
        .get(1)
        .map(|s| s.trim())
        .filter(|s| !s.is_empty());

    let mut queries = Vec::new();
    let push_unique = |list: &mut Vec<String>, q: String| {
        let trimmed = q.trim().to_string();
        if !trimmed.is_empty() && !list.iter().any(|e| e.eq_ignore_ascii_case(&trimmed)) {
            list.push(trimmed);
        }
    };

    if let Some(artist) = primary_artist
        && !core.is_empty()
    {
        push_unique(&mut queries, format!("{core} {artist}"));
    }
    if !core.is_empty() {
        push_unique(&mut queries, core.clone());
    }

    // Series stem without trailing volume number (e.g. `にじエロトラップダンジョン部5` -> `にじエロトラップダンジョン部`)
    if let Some(series_stem) = strip_trailing_volume_marker(&core) {
        push_unique(&mut queries, series_stem);
    }

    // Subtitle-stripped primary stem (e.g. `まこちゃん開発日記2～寝取られ…～` -> `まこちゃん開発日記2`)
    if let Some(main_head) = strip_subtitle_tail(&core) {
        push_unique(&mut queries, main_head.clone());
        if let Some(head_series) = strip_trailing_volume_marker(&main_head) {
            push_unique(&mut queries, head_series);
        }
    }

    // If title body contains `【...】` or `[...]`, offer a spaced fallback without bracket glyphs.
    let unbracketed = replace_inner_brackets_with_spaces(&core);
    if !unbracketed.is_empty() && unbracketed != core {
        push_unique(&mut queries, unbracketed);
    }

    // Split CJK/ASCII boundary (e.g. `服従OL` -> `服従 OL`, `欲求Analyze` -> `欲求 Analyze`)
    let split_mixed = insert_cjk_ascii_spaces(&core);
    if !split_mixed.is_empty() && split_mixed != core {
        push_unique(&mut queries, split_mixed);
    }

    if let Some(alt) = secondary_half
        && alt.chars().count() >= 3
    {
        push_unique(&mut queries, alt);
    }

    if let Some(alt_artist) = secondary_artist
        && !core.is_empty()
        && queries.len() < 4
    {
        push_unique(&mut queries, format!("{core} {alt_artist}"));
    }

    let raw_trimmed = title.trim();
    if queries.is_empty() && !raw_trimmed.is_empty() {
        push_unique(&mut queries, raw_trimmed.to_string());
    }

    queries.truncate(4);
    queries
}

/// Sanitize a free-text query before sending to nhentai `/api/v2/search`.
/// Critically replaces `-` so nhentai does NOT interpret `-word` (e.g. `-Sleeping Beauties-`)
/// as an exclusion operator (`NOT word`), and strips decorative symbols that break tokenization.
pub fn sanitize_nhentai_text_query(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| match c {
            '-' | '_' | '～' | '~' | '―' | '─' | '❤' | '♥' | '♡' | '★' | '☆' | '♪' | '♂'
            | '♀' | '○' | '〇' | '●' | '…' => ' ',
            other => other,
        })
        .collect();
    collapse_whitespace(&cleaned)
}

/// Build structured nhentai tag + page-range queries (`artist:"..." pages:>=lo pages:<=hi`)
/// that bypass nhentai's CJK full-text tokenization flaws.
pub fn build_nhentai_structured_queries(
    artists: &[String],
    aliases: Option<&ArtistAliasMap>,
    local_pages: u32,
) -> Vec<String> {
    if local_pages == 0 || artists.is_empty() {
        return Vec::new();
    }
    let tol = if local_pages >= 60 { 5 } else { 4 };
    let lo = local_pages.saturating_sub(tol).max(1);
    let hi = local_pages.saturating_add(tol);
    let pages_clause = format!("pages:>={lo} pages:<={hi}");

    let mut out = Vec::new();
    let push_q = |list: &mut Vec<String>, q: String| {
        if !list.iter().any(|e| e.eq_ignore_ascii_case(&q)) {
            list.push(q);
        }
    };

    if let Some(map) = aliases {
        for romaji_artist in map.resolve_romaji_artists(artists).into_iter().take(2) {
            push_q(
                &mut out,
                format!("{} {pages_clause}", format_nh_tag_filter("artist", &romaji_artist)),
            );
        }
        if let Some(romaji_group) = map.resolve_romaji_groups(artists).into_iter().next() {
            push_q(
                &mut out,
                format!("{} {pages_clause}", format_nh_tag_filter("group", &romaji_group)),
            );
        }
    } else {
        for name in artists {
            let trimmed = name.trim();
            if trimmed.len() >= 2
                && trimmed.is_ascii()
                && !trimmed.chars().all(|c| c.is_ascii_digit() || c == '.' || c == '-')
            {
                push_q(
                    &mut out,
                    format!(
                        "{} {pages_clause}",
                        format_nh_tag_filter("artist", &trimmed.to_ascii_lowercase())
                    ),
                );
                if out.len() >= 2 {
                    break;
                }
            }
        }
    }

    // Fallback: Japanese primary artist name + page range (also supported by nhentai v2!)
    if out.is_empty()
        && let Some(first) = artists.first()
    {
        let clean = sanitize_nhentai_text_query(first);
        if clean.chars().count() >= 2 {
            push_q(&mut out, format!("{clean} {pages_clause}"));
        }
    }

    // Cap structured fallback to at most 2 high-value queries to stay well within nhentai rate limits.
    out.truncate(2);
    out
}

fn format_nh_tag_filter(ns: &str, name: &str) -> String {
    let clean = name.trim().replace('"', "");
    if clean.contains(' ') || clean.contains('-') || clean.contains('.') {
        format!("{ns}:\"{clean}\"")
    } else {
        format!("{ns}:{clean}")
    }
}

fn strip_subtitle_tail(title: &str) -> Option<String> {
    for sep in ['～', '~', '―', '─'] {
        if let Some((head, _)) = title.split_once(sep) {
            let clean = head.trim();
            if clean.chars().count() >= 4 && clean.len() < title.len() {
                return Some(clean.to_string());
            }
        }
    }
    for marker in [" + ", "+おまけ", "＋おまけ", " 整合", " 暂"] {
        if let Some((head, _)) = title.split_once(marker) {
            let clean = head.trim();
            if clean.chars().count() >= 3 && clean.len() < title.len() {
                return Some(clean.to_string());
            }
        }
    }
    None
}

fn insert_cjk_ascii_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    let mut prev_is_cjk: Option<bool> = None;
    for ch in s.chars() {
        let is_cjk = matches!(
            ch as u32,
            0x3040..=0x30FF | 0x3400..=0x4DBF | 0x4E00..=0x9FFF | 0xAC00..=0xD7AF
        );
        let is_ascii_alnum = ch.is_ascii_alphanumeric();
        if is_cjk || is_ascii_alnum {
            if let Some(prev) = prev_is_cjk
                && prev != is_cjk
            {
                out.push(' ');
            }
            prev_is_cjk = Some(is_cjk);
        } else {
            prev_is_cjk = None;
        }
        out.push(ch);
    }
    collapse_whitespace(&out)
}

fn split_and_clean_search_title(raw: &str) -> (String, Option<String>) {
    // Preserve meaningful in-title brackets while stripping leading/trailing metadata brackets.
    let body = extract_title_preserving_inner_brackets(raw);

    // Split bilingual titles separated by `|`, `｜`, ` - `, or Windows-sanitized ` _ `
    let (first, second) = if let Some((a, b)) = body.split_once('|') {
        (a, Some(b))
    } else if let Some((a, b)) = body.split_once('｜') {
        (a, Some(b))
    } else if let Some((a, b)) = body.split_once(" - ") {
        (a, Some(b))
    } else if let Some((a, b)) = body.split_once(" _ ") {
        (a, Some(b))
    } else {
        (body.as_str(), None)
    };

    let clean_primary = collapse_whitespace(first);
    let clean_secondary = second
        .map(extract_title_preserving_inner_brackets)
        .map(|s| collapse_whitespace(&s))
        .filter(|s| !s.is_empty() && s != &clean_primary);

    (clean_primary, clean_secondary)
}

fn strip_trailing_volume_marker(title: &str) -> Option<String> {
    let trimmed = title.trim();
    // Strip trailing `vol.1`, `vol 2`, `v.3`, `第2話`, or bare trailing digits/ranges like `5` / `3-6`
    let lower = trimmed.to_ascii_lowercase();
    for marker in [" vol.", " vol ", " part ", " ch.", " #"] {
        if let Some(idx) = lower.rfind(marker) {
            let base = trimmed[..idx].trim();
            if base.chars().count() >= 4 {
                return Some(base.to_string());
            }
        }
    }

    let stripped = trimmed.trim_end_matches(|c: char| {
        c.is_ascii_digit() || matches!(c, '.' | '-' | '~' | '～' | ' ' | '!' | '?' | '！' | '？')
    });
    if stripped.len() < trimmed.len() && stripped.chars().count() >= 4 {
        Some(stripped.trim().to_string())
    } else {
        None
    }
}

fn replace_inner_brackets_with_spaces(s: &str) -> String {
    let replaced: String = s
        .chars()
        .map(|c| match c {
            '[' | ']' | '【' | '】' | '［' | '］' | '(' | ')' | '（' | '）' => ' ',
            other => other,
        })
        .collect();
    collapse_whitespace(&replaced)
}

fn collapse_whitespace(s: &str) -> String {
    s.split_whitespace().collect::<Vec<_>>().join(" ")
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
/// pre-hydration artist substring checks, and language version tie-breaking.
pub fn score_candidate_detailed(cand: &FetchedMetadata, ctx: &MatchContext<'_>) -> u8 {
    let title_hit = compute_title_match_strength(cand, ctx.local_title_norm);
    let artist_hit = matches_any_artist(cand, ctx.local_artists);
    let page_diff = if ctx.local_pages > 0 && cand.page_count > 0 {
        Some((ctx.local_pages as i32 - cand.page_count as i32).abs())
    } else {
        None
    };

    // Exact cover SHA-1 match: guaranteed high confidence (>= 75), ranked by page closeness
    // and preferred language (matching local language, or Chinese translation by default).
    if ctx.hash_matched {
        let mut score: i32 = 75;
        if let Some(diff) = page_diff {
            if diff == 0 {
                score += 15;
            } else if diff <= 2 {
                score += 12;
            } else if diff <= 5 {
                score += 8;
            } else if diff <= 10 {
                score += 3;
            } else if diff > 20 {
                score -= 3;
            }
        }
        if !ctx.local_lang.is_empty() && cand.language_badge == ctx.local_lang {
            score += 6;
        } else if cand.language_badge == "中" {
            score += 4;
        }
        if title_hit >= 2 {
            score += 3;
        } else if title_hit == 1 {
            score += 2;
        }
        if artist_hit {
            score += 2;
        }
        return score.clamp(75, 100) as u8;
    }

    let mut score: i32 = 15;
    match title_hit {
        2 => score += 45,
        1 => score += 28,
        _ => {}
    }

    if let Some(diff) = page_diff {
        if diff == 0 {
            score += 25;
        } else if diff <= 3 {
            score += 18;
        } else if diff <= 6 {
            score += 8;
        } else if diff > 15 {
            score -= 15;
        }
    }

    if artist_hit {
        score += 20;
    }

    if !ctx.local_lang.is_empty() && cand.language_badge == ctx.local_lang {
        score += 6;
    } else if ctx.local_lang.is_empty() && cand.language_badge == "中" {
        score += 3;
    }

    // Hard false-positive guard: without a cover SHA-1 hash match or any title match,
    // same-artist + same-page-count alone must never cross the batch auto-accept threshold (55).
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
            let norm = normalize_title(piece);
            if norm.is_empty() {
                continue;
            }
            if norm == local_title_norm {
                return 2;
            }
            let cand_chars = norm.chars().count();
            let min_len = local_chars.min(cand_chars);
            let max_len = local_chars.max(cand_chars);
            // Avoid matching distinct volume numbers (e.g. `Title 3` vs `Title 5`)
            let cand_tail_digit = trailing_ascii_digits(&norm);
            let conflicting_vol =
                !local_tail_digit.is_empty() && !cand_tail_digit.is_empty() && local_tail_digit != cand_tail_digit;

            if !conflicting_vol
                && min_len >= 3
                && (min_len * 2 >= max_len || min_len >= 6)
                && (norm.contains(local_title_norm) || local_title_norm.contains(&norm))
            {
                best = best.max(1);
            } else if !conflicting_vol
                && min_len >= 6
                && dice_char_bigram_similarity(local_title_norm, &norm) >= 0.78
            {
                // Tolerates minor censoring differences like `おま●こ...` vs `おまんこ...`
                best = best.max(1);
            }
        }
    }
    best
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
        if in_tags {
            return true;
        }
        // Pre-hydration nhentai v2 search items carry `[Circle (Artist)]` inside titles.
        if low.chars().count() >= 2
            && (title_en_low.contains(&low) || title_jp_low.contains(&low))
        {
            return true;
        }
        false
    })
}

fn build_agent(cfg: &OnlineFetchConfig) -> Result<ureq::Agent, MetadataError> {
    let (agent_cfg, _route) =
        build_agent_config(cfg.proxy_mode, cfg.proxy_url.as_deref(), HTTP_TIMEOUT)?;
    Ok(agent_cfg.into())
}

/// Probe HTTPS connectivity through the configured network mode (System / Direct / Custom)
/// and return a concise status message with round-trip latency.
pub fn test_network_connectivity(cfg: &OnlineFetchConfig) -> Result<String, MetadataError> {
    let (agent_cfg, route_desc) =
        build_agent_config(cfg.proxy_mode, cfg.proxy_url.as_deref(), PROBE_TIMEOUT)?;
    let agent: ureq::Agent = agent_cfg.into();

    let started = Instant::now();
    let res = agent
        .get("https://api.e-hentai.org/api.php")
        .header("Accept", "application/json")
        .call();
    let elapsed_ms = started.elapsed().as_millis();

    match res {
        Ok(_) => Ok(format!("連線成功（{elapsed_ms} ms ｜ {route_desc}）")),
        Err(ureq::Error::StatusCode(code)) if (200..500).contains(&code) => {
            Ok(format!("連線成功（HTTP {code}，{elapsed_ms} ms ｜ {route_desc}）"))
        }
        Err(e) => Err(MetadataError::Http(format!(
            "連線失敗（{route_desc}）：{e}"
        ))),
    }
}

fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|c| c.load(Ordering::Acquire))
}

/// Sleep for `duration` while waking every 100ms to check the cancellation flag.
/// Returns `false` if cancelled before completion.
pub fn sleep_cancelable(duration: Duration, cancel: Option<&AtomicBool>) -> bool {
    let deadline = Instant::now() + duration;
    while Instant::now() < deadline {
        if is_cancelled(cancel) {
            return false;
        }
        let rem = deadline.saturating_duration_since(Instant::now());
        std::thread::sleep(rem.min(Duration::from_millis(100)));
    }
    !is_cancelled(cancel)
}

fn enforce_host_rate_limit(
    host: RateHost,
    preset: BatchIntervalPreset,
    cancel: Option<&AtomicBool>,
) -> Result<(), MetadataError> {
    if is_cancelled(cancel) {
        return Err(MetadataError::Cancelled);
    }
    let min_interval = host.min_interval(preset);
    let wait_for = {
        let Ok(mut guard) = LAST_HOST_REQUEST_AT.lock() else {
            return Ok(());
        };
        let map = guard.get_or_insert_with(HashMap::new);
        let wait = map
            .get(&host)
            .and_then(|last| min_interval.checked_sub(last.elapsed()))
            .unwrap_or(Duration::ZERO);
        map.insert(host, Instant::now() + wait);
        wait
    };
    if !wait_for.is_zero() && !sleep_cancelable(wait_for, cancel) {
        return Err(MetadataError::Cancelled);
    }
    Ok(())
}

fn get_nhentai_v2_json(
    agent: &ureq::Agent,
    url: &str,
    api_key: Option<&str>,
    preset: BatchIntervalPreset,
    cancel: Option<&AtomicBool>,
) -> Result<String, MetadataError> {
    for attempt in 0..=BACKOFF_SCHEDULE_SECS.len() {
        enforce_host_rate_limit(RateHost::Nhentai, preset, cancel)?;
        let mut req = agent.get(url).header("Accept", "application/json");
        if let Some(key) = api_key.map(str::trim).filter(|s| !s.is_empty()) {
            req = req.header("Authorization", &format_auth_header(key));
        }

        match req.call() {
            Ok(mut resp) => {
                return resp
                    .body_mut()
                    .read_to_string()
                    .map_err(|e| MetadataError::Http(format!("讀取 nhentai 回應失敗：{e}")));
            }
            Err(ureq::Error::StatusCode(401)) => {
                return Err(MetadataError::AuthRejected(
                    "nhentai API Key 無效或已過期（HTTP 401），請於設定重新核對 API Key"
                        .to_string(),
                ));
            }
            Err(ureq::Error::StatusCode(403)) => {
                return Err(MetadataError::AuthRejected(
                    "nhentai 拒絕連線（HTTP 403 / Cloudflare 或 API 權限不足），請核對 API Key 與代理設定"
                        .to_string(),
                ));
            }
            Err(ureq::Error::StatusCode(404)) => {
                return Err(MetadataError::Http(format!("nhentai 查無目標端點或畫廊（HTTP 404）：{url}")));
            }
            Err(ureq::Error::StatusCode(429)) => {
                if let Some(&delay_secs) = BACKOFF_SCHEDULE_SECS.get(attempt) {
                    if !sleep_cancelable(Duration::from_secs(delay_secs), cancel) {
                        return Err(MetadataError::Cancelled);
                    }
                    continue;
                }
                return Err(MetadataError::RateLimited(
                    "nhentai 請求頻率受限（HTTP 429，退避重試後仍受限）".to_string(),
                ));
            }
            Err(ureq::Error::StatusCode(code)) if (500..=599).contains(&code) => {
                if let Some(&delay_secs) = BACKOFF_SCHEDULE_SECS.get(attempt) {
                    if !sleep_cancelable(Duration::from_secs(delay_secs), cancel) {
                        return Err(MetadataError::Cancelled);
                    }
                    continue;
                }
                return Err(MetadataError::Http(format!(
                    "nhentai 伺服器暫時異常（HTTP {code}）"
                )));
            }
            Err(e) => {
                if let Some(&delay_secs) = BACKOFF_SCHEDULE_SECS.get(attempt) {
                    if !sleep_cancelable(Duration::from_secs(delay_secs), cancel) {
                        return Err(MetadataError::Cancelled);
                    }
                    continue;
                }
                return Err(MetadataError::Http(format!("請求 nhentai 失敗：{e}")));
            }
        }
    }

    Err(MetadataError::Http("請求 nhentai 失敗".to_string()))
}

fn get_ehentai_html(
    agent: &ureq::Agent,
    url: &str,
    preset: BatchIntervalPreset,
    cancel: Option<&AtomicBool>,
) -> Result<String, MetadataError> {
    for attempt in 0..=BACKOFF_SCHEDULE_SECS.len() {
        enforce_host_rate_limit(RateHost::EHentaiWeb, preset, cancel)?;
        match agent.get(url).call() {
            Ok(mut resp) => {
                let html = resp
                    .body_mut()
                    .read_to_string()
                    .map_err(|e| MetadataError::Http(format!("讀取 E-Hentai 回應失敗：{e}")))?;
                if html.contains("Your IP address has been temporarily banned") {
                    return Err(MetadataError::RateLimited(
                        "E-Hentai 暫時限制目前 IP 存取（請稍候或切換代理節點）".to_string(),
                    ));
                }
                return Ok(html);
            }
            Err(ureq::Error::StatusCode(429)) => {
                if let Some(&delay_secs) = BACKOFF_SCHEDULE_SECS.get(attempt) {
                    if !sleep_cancelable(Duration::from_secs(delay_secs), cancel) {
                        return Err(MetadataError::Cancelled);
                    }
                    continue;
                }
                return Err(MetadataError::RateLimited(
                    "E-Hentai 請求過於頻繁（HTTP 429）".to_string(),
                ));
            }
            Err(e) => {
                if let Some(&delay_secs) = BACKOFF_SCHEDULE_SECS.get(attempt) {
                    if !sleep_cancelable(Duration::from_secs(delay_secs), cancel) {
                        return Err(MetadataError::Cancelled);
                    }
                    continue;
                }
                return Err(MetadataError::Http(format!("請求 E-Hentai 失敗：{e}")));
            }
        }
    }
    Err(MetadataError::Http("請求 E-Hentai 失敗".to_string()))
}

/// Fetch exact metadata by nhentai code/URL or E-Hentai URL.
pub fn fetch_by_reference(
    input: &str,
    cfg: &OnlineFetchConfig,
) -> Result<FetchedMetadata, MetadataError> {
    let reference = parse_online_reference(input)?;
    let agent = build_agent(cfg)?;

    match reference {
        OnlineReference::Nhentai { id } => {
            let url = format!("https://nhentai.net/api/v2/galleries/{id}");
            let body = get_nhentai_v2_json(
                &agent,
                &url,
                cfg.nhentai_api_key.as_deref(),
                cfg.interval_preset,
                None,
            )?;
            let mut meta = parse_nhentai_gallery_json(&body)?;
            meta.confidence = 100;
            Ok(meta)
        }
        OnlineReference::EHentai { gid, token } => {
            let mut list =
                fetch_ehentai_gdata(&agent, &[(gid, token)], cfg.interval_preset, None)?;
            let mut meta = list
                .pop()
                .ok_or_else(|| MetadataError::Parse("E-Hentai 查無對應畫廊".to_string()))?;
            meta.confidence = 100;
            Ok(meta)
        }
    }
}

/// Smart multi-pass search on nhentai API v2 with full page-1 candidate scoring and
/// `/api/v2/galleries/{id}` hydration for full tags.
pub fn smart_search_nhentai(
    title: &str,
    artists: &[String],
    local_pages: u32,
    cfg: &OnlineFetchConfig,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    smart_search_nhentai_with_options(title, artists, local_pages, "", cfg, None, 3)
}

/// Cancel-aware nhentai v2 search supporting custom language preference and hydration cap
/// (batch mode uses `hydrate_limit = 1` to halve API calls).
pub fn smart_search_nhentai_with_options(
    title: &str,
    artists: &[String],
    local_pages: u32,
    local_lang: &str,
    cfg: &OnlineFetchConfig,
    cancel: Option<&AtomicBool>,
    hydrate_limit: usize,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    smart_search_nhentai_with_aliases(
        title,
        artists,
        local_pages,
        local_lang,
        None,
        cfg,
        cancel,
        hydrate_limit,
    )
}

/// Full-featured nhentai v2 smart search:
/// 1. Runs sanitized free-text queries (preventing `-word` exclusion bugs, splitting subtitles & CJK/ASCII).
/// 2. If no confident match (`>= 70`) is found and `local_pages > 0`, runs structured
///    `artist:"<romaji>" pages:>=lo pages:<=hi` / `group:"<romaji>"` fallback queries
///    (using self-learned Romaji aliases from already-matched library books) to bypass
///    nhentai's CJK full-text tokenization limitations.
/// 3. Hydrates top candidate(s) via `/api/v2/galleries/{id}` for complete tags.
#[allow(clippy::too_many_arguments)]
pub fn smart_search_nhentai_with_aliases(
    title: &str,
    artists: &[String],
    local_pages: u32,
    local_lang: &str,
    aliases: Option<&ArtistAliasMap>,
    cfg: &OnlineFetchConfig,
    cancel: Option<&AtomicBool>,
    hydrate_limit: usize,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    let queries = build_smart_queries(title, artists);
    let structured_queries = build_nhentai_structured_queries(artists, aliases, local_pages);
    if queries.is_empty() && structured_queries.is_empty() {
        return Ok(Vec::new());
    }
    let agent = build_agent(cfg)?;
    let local_norm = normalize_title(title);
    let expanded_artists = aliases
        .map(|m| m.expand_artists(artists))
        .unwrap_or_else(|| artists.to_vec());
    let score_ctx = MatchContext {
        local_title_norm: &local_norm,
        local_pages,
        local_artists: &expanded_artists,
        local_lang,
        hash_matched: false,
    };

    let mut all_candidates: Vec<FetchedMetadata> = Vec::new();
    let mut seen_urls: HashSet<String> = HashSet::new();
    let mut sent_queries: HashSet<String> = HashSet::new();

    // Phase 1: Pick at most 2 highest-value sanitized free-text queries to avoid 429 bursts.
    // For titles >= 5 chars, prefer bare title + series/subtitle stem (avoids JP artist mismatch);
    // for very short titles (<= 4 chars), keep `title + artist` first for disambiguation.
    let (core_title, _) = split_and_clean_search_title(title);
    let mut phase1_queries: Vec<String> = Vec::with_capacity(2);
    if core_title.chars().count() >= 5 && queries.len() >= 2 {
        phase1_queries.push(queries[1].clone()); // bare clean title first
        if let Some(stem) = queries.get(2) {
            phase1_queries.push(stem.clone());
        } else {
            phase1_queries.push(queries[0].clone());
        }
    } else {
        phase1_queries.extend(queries.into_iter().take(2));
    }

    for raw_q in &phase1_queries {
        if is_cancelled(cancel) {
            return Err(MetadataError::Cancelled);
        }
        let q = sanitize_nhentai_text_query(raw_q);
        if q.is_empty() || !sent_queries.insert(q.to_ascii_lowercase()) {
            continue;
        }
        let encoded = percent_encode_query(&q);
        let url = format!("https://nhentai.net/api/v2/search?query={encoded}");
        let body = get_nhentai_v2_json(
            &agent,
            &url,
            cfg.nhentai_api_key.as_deref(),
            cfg.interval_preset,
            cancel,
        )?;
        let (batch, _total) = parse_nhentai_search_page_json(&body, 25)?;
        for mut item in batch {
            if seen_urls.insert(item.source_url.clone()) {
                item.confidence = score_candidate_detailed(&item, &score_ctx);
                all_candidates.push(item);
            }
        }
        if all_candidates.iter().any(|c| c.confidence >= 75) {
            break;
        }
    }

    // Phase 2: Structured artist/group + page-range fallback when title search missed
    if !all_candidates.iter().any(|c| c.confidence >= 70) {
        for sq in &structured_queries {
            if is_cancelled(cancel) {
                return Err(MetadataError::Cancelled);
            }
            if !sent_queries.insert(sq.to_ascii_lowercase()) {
                continue;
            }
            let encoded = percent_encode_query(sq);
            let url_p1 = format!("https://nhentai.net/api/v2/search?query={encoded}&page=1");
            let body_p1 = get_nhentai_v2_json(
                &agent,
                &url_p1,
                cfg.nhentai_api_key.as_deref(),
                cfg.interval_preset,
                cancel,
            )?;
            let (batch_p1, total) = parse_nhentai_search_page_json(&body_p1, 25)?;
            for mut item in batch_p1 {
                if seen_urls.insert(item.source_url.clone()) {
                    item.confidence = score_candidate_detailed(&item, &score_ctx);
                    all_candidates.push(item);
                }
            }
            if all_candidates.iter().any(|c| c.confidence >= 75) {
                break;
            }
            // If artist + page window returned 26..=100 galleries, check page 2 as well
            if total > 25 && total <= 100 && !is_cancelled(cancel) {
                let url_p2 = format!("https://nhentai.net/api/v2/search?query={encoded}&page=2");
                if let Ok(body_p2) = get_nhentai_v2_json(
                    &agent,
                    &url_p2,
                    cfg.nhentai_api_key.as_deref(),
                    cfg.interval_preset,
                    cancel,
                )
                    && let Ok((batch_p2, _)) = parse_nhentai_search_page_json(&body_p2, 25)
                {
                    for mut item in batch_p2 {
                        if seen_urls.insert(item.source_url.clone()) {
                            item.confidence = score_candidate_detailed(&item, &score_ctx);
                            all_candidates.push(item);
                        }
                    }
                }
                if all_candidates.iter().any(|c| c.confidence >= 75) {
                    break;
                }
            }
        }
    }

    all_candidates.sort_by_key(|a| std::cmp::Reverse(a.confidence));
    all_candidates.truncate(3);

    // Hydrate top candidate(s) from `/api/v2/galleries/{id}` when v2 search returned tag_ids only.
    let mut hydrated = 0usize;
    for cand in &mut all_candidates {
        if hydrated >= hydrate_limit {
            break;
        }
        if !cand.tags.is_empty() || cand.confidence < 45 {
            continue;
        }
        if let Some(id_str) = extract_nhentai_id(&cand.source_url) {
            if is_cancelled(cancel) {
                return Err(MetadataError::Cancelled);
            }
            let detail_url = format!("https://nhentai.net/api/v2/galleries/{id_str}");
            if let Ok(detail_body) = get_nhentai_v2_json(
                &agent,
                &detail_url,
                cfg.nhentai_api_key.as_deref(),
                cfg.interval_preset,
                cancel,
            )
                && let Ok(mut full) = parse_nhentai_gallery_json(&detail_body)
            {
                let rescored = score_candidate_detailed(&full, &score_ctx);
                full.confidence = rescored.max(cand.confidence);
                *cand = full;
            }
            hydrated += 1;
        }
    }

    all_candidates.sort_by_key(|a| std::cmp::Reverse(a.confidence));
    Ok(all_candidates)
}

/// Built-in fallback: search E-Hentai via exact cover SHA-1 hash first (high confidence >= 75),
/// then title search (`&f_sh=on&f_cats=0`), and hydrate complete tags via `api.e-hentai.org/api.php`.
pub fn search_ehentai_candidates(
    title: &str,
    cover_sha1: &str,
    local_pages: u32,
    artists: &[String],
    cfg: &OnlineFetchConfig,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    search_ehentai_candidates_with_options(title, cover_sha1, local_pages, artists, "", cfg, None)
}

/// Cancel-aware E-Hentai candidate search with explicit cover SHA-1 hash scoring and language hint.
pub fn search_ehentai_candidates_with_options(
    title: &str,
    cover_sha1: &str,
    local_pages: u32,
    artists: &[String],
    local_lang: &str,
    cfg: &OnlineFetchConfig,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    let agent = build_agent(cfg)?;
    let lookup = lookup_ehentai_links_with_agent(
        &agent,
        title,
        cover_sha1,
        artists,
        cfg.interval_preset,
        cancel,
    )?;
    if lookup.pairs.is_empty() {
        return Ok(Vec::new());
    }

    let mut list = fetch_ehentai_gdata(&agent, &lookup.pairs, cfg.interval_preset, cancel)?;
    let local_norm = normalize_title(title);
    let score_ctx = MatchContext {
        local_title_norm: &local_norm,
        local_pages,
        local_artists: artists,
        local_lang,
        hash_matched: lookup.hash_matched,
    };

    for item in &mut list {
        item.confidence = score_candidate_detailed(item, &score_ctx);
    }
    list.sort_by_key(|a| std::cmp::Reverse(a.confidence));
    list.truncate(3);
    Ok(list)
}

/// Lookup E-Hentai `(gid, token)` candidates for a book (SHA-1 hash first, then title search).
/// Useful for batch pipelines that collect links across multiple books and hydrate `gdata` in batches of 25.
pub fn lookup_ehentai_links(
    title: &str,
    cover_sha1: &str,
    artists: &[String],
    cfg: &OnlineFetchConfig,
    cancel: Option<&AtomicBool>,
) -> Result<EhLinkLookup, MetadataError> {
    let agent = build_agent(cfg)?;
    lookup_ehentai_links_with_agent(
        &agent,
        title,
        cover_sha1,
        artists,
        cfg.interval_preset,
        cancel,
    )
}

/// Hydrate up to any number of `(gid, token)` pairs via `api.e-hentai.org/api.php` in chunks of 25.
pub fn fetch_ehentai_gdata_batch(
    gidlist: &[(u64, String)],
    cfg: &OnlineFetchConfig,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    let agent = build_agent(cfg)?;
    fetch_ehentai_gdata(&agent, gidlist, cfg.interval_preset, cancel)
}

fn lookup_ehentai_links_with_agent(
    agent: &ureq::Agent,
    title: &str,
    cover_sha1: &str,
    artists: &[String],
    preset: BatchIntervalPreset,
    cancel: Option<&AtomicBool>,
) -> Result<EhLinkLookup, MetadataError> {
    let mut last_err: Option<MetadataError> = None;

    // Strategy 1: Exact cover SHA-1 hash lookup (includes expunged galleries via `fs_exp=on&f_sh=on`)
    let sha1_clean = cover_sha1.trim();
    if sha1_clean.len() == 40 && sha1_clean.chars().all(|c| c.is_ascii_hexdigit()) {
        let url = format!("https://e-hentai.org/?f_shash={sha1_clean}&fs_exp=on&f_sh=on");
        match get_ehentai_html(agent, &url, preset, cancel) {
            Ok(html) => {
                let pairs = parse_ehentai_links_from_html(&html, 10);
                if !pairs.is_empty() {
                    return Ok(EhLinkLookup {
                        pairs,
                        hash_matched: true,
                    });
                }
            }
            Err(e @ MetadataError::Cancelled | e @ MetadataError::RateLimited(_)) => return Err(e),
            Err(e) => last_err = Some(e),
        }
    }

    // Strategy 2: Title search with `&f_sh=on&f_cats=0` so older/replaced galleries are visible
    let queries = build_smart_queries(title, artists);
    let mut pairs: Vec<(u64, String)> = Vec::new();
    let mut seen_gids: HashSet<u64> = HashSet::new();

    // Prefer clean title first on E-Hentai, then artist/series fallback (at most 2 web queries)
    let mut eh_queries: Vec<&str> = Vec::new();
    if queries.len() >= 2 {
        eh_queries.push(&queries[1]);
        eh_queries.push(&queries[0]);
    } else if let Some(first) = queries.first() {
        eh_queries.push(first);
    }
    if let Some(third) = queries.get(2)
        && eh_queries.len() < 2
    {
        eh_queries.push(third);
    }

    for q in eh_queries {
        if is_cancelled(cancel) {
            return Err(MetadataError::Cancelled);
        }
        let encoded = percent_encode_query(q);
        let url = format!("https://e-hentai.org/?f_search={encoded}&f_sh=on&f_cats=0");
        match get_ehentai_html(agent, &url, preset, cancel) {
            Ok(html) => {
                last_err = None;
                for (gid, tok) in parse_ehentai_links_from_html(&html, 8) {
                    if seen_gids.insert(gid) {
                        pairs.push((gid, tok));
                    }
                }
                if !pairs.is_empty() {
                    break;
                }
            }
            Err(e @ MetadataError::Cancelled | e @ MetadataError::RateLimited(_)) => return Err(e),
            Err(e) => last_err = Some(e),
        }
    }

    if pairs.is_empty()
        && let Some(err) = last_err
    {
        return Err(err);
    }

    Ok(EhLinkLookup {
        pairs,
        hash_matched: false,
    })
}

fn fetch_ehentai_gdata(
    agent: &ureq::Agent,
    gidlist: &[(u64, String)],
    preset: BatchIntervalPreset,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    if gidlist.is_empty() {
        return Ok(Vec::new());
    }

    let mut all_meta = Vec::with_capacity(gidlist.len());
    for chunk in gidlist.chunks(EH_GDATA_MAX_BATCH) {
        let payload: Vec<serde_json::Value> = chunk
            .iter()
            .map(|(g, t)| serde_json::json!([g, t]))
            .collect();
        let req_body = serde_json::json!({
            "method": "gdata",
            "gidlist": payload,
            "namespace": 1
        })
        .to_string();

        let mut body_opt = None;
        for attempt in 0..=BACKOFF_SCHEDULE_SECS.len() {
            enforce_host_rate_limit(RateHost::EHentaiApi, preset, cancel)?;
            match agent
                .post("https://api.e-hentai.org/api.php")
                .header("Content-Type", "application/json")
                .send(req_body.as_bytes())
            {
                Ok(mut resp) => {
                    let text = resp
                        .body_mut()
                        .read_to_string()
                        .map_err(|e| MetadataError::Http(e.to_string()))?;
                    if text.contains("Your IP address has been temporarily banned") {
                        return Err(MetadataError::RateLimited(
                            "E-Hentai API 暫時限制目前 IP 存取".to_string(),
                        ));
                    }
                    body_opt = Some(text);
                    break;
                }
                Err(ureq::Error::StatusCode(429)) => {
                    if let Some(&delay_secs) = BACKOFF_SCHEDULE_SECS.get(attempt) {
                        if !sleep_cancelable(Duration::from_secs(delay_secs), cancel) {
                            return Err(MetadataError::Cancelled);
                        }
                        continue;
                    }
                    return Err(MetadataError::RateLimited(
                        "E-Hentai API 請求過於頻繁（HTTP 429）".to_string(),
                    ));
                }
                Err(e) => {
                    if let Some(&delay_secs) = BACKOFF_SCHEDULE_SECS.get(attempt) {
                        if !sleep_cancelable(Duration::from_secs(delay_secs), cancel) {
                            return Err(MetadataError::Cancelled);
                        }
                        continue;
                    }
                    return Err(MetadataError::Http(format!("請求 E-Hentai API 失敗: {e}")));
                }
            }
        }
        let body = body_opt.ok_or_else(|| MetadataError::Http("請求 E-Hentai API 失敗".into()))?;
        all_meta.extend(parse_ehentai_gdata_list_json(&body)?);
    }

    Ok(all_meta)
}

/// Query a user-configured third-party metadata source (URL template with `{query}` / `{sha1}`).
pub fn search_custom_source(
    source: &CustomMetadataSource,
    title: &str,
    cover_sha1: &str,
    local_pages: u32,
    artists: &[String],
    cfg: &OnlineFetchConfig,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    let query = build_smart_queries(title, artists)
        .into_iter()
        .next()
        .unwrap_or_else(|| title.trim().to_string());
    let encoded_q = percent_encode_query(&query);

    let url = if source.search_url_template.contains("{query}")
        || source.search_url_template.contains("{sha1}")
    {
        source
            .search_url_template
            .replace("{query}", &encoded_q)
            .replace("{sha1}", cover_sha1.trim())
    } else if source.search_url_template.contains('?') {
        format!("{}&query={encoded_q}", source.search_url_template)
    } else {
        format!("{}?query={encoded_q}", source.search_url_template)
    };

    let agent = build_agent(cfg)?;
    enforce_host_rate_limit(RateHost::Custom, cfg.interval_preset, None)?;

    let mut req = agent.get(&url).header("Accept", "application/json");
    if !source.api_key.trim().is_empty() {
        let header_val = format_auth_header(&source.api_key);
        req = req
            .header("Authorization", &header_val)
            .header("X-API-Key", source.api_key.trim());
    }

    let body = req
        .call()
        .map_err(|e| MetadataError::Http(format!("第三方來源 [{}] 請求失敗: {e}", source.name)))?
        .body_mut()
        .read_to_string()
        .map_err(|e| MetadataError::Http(e.to_string()))?;

    let mut list = parse_custom_source_json(&body, &source.name, 3)?;
    let local_norm = normalize_title(title);
    for item in &mut list {
        item.confidence = score_candidate(item, &local_norm, local_pages, artists);
    }
    list.sort_by_key(|a| std::cmp::Reverse(a.confidence));
    list.truncate(3);
    Ok(list)
}

// ── Pure JSON & HTML Parsers (100% unit-testable offline) ────────────────────

#[derive(Debug, Deserialize)]
struct NhGallery {
    id: serde_json::Value,
    #[serde(default)]
    media_id: Option<String>,
    /// Present in `/api/v2/galleries/{id}` and legacy v1 responses.
    #[serde(default)]
    title: Option<NhTitle>,
    /// Flat title fields returned by `/api/v2/search`.
    #[serde(default)]
    english_title: Option<String>,
    #[serde(default)]
    japanese_title: Option<String>,
    #[serde(default)]
    cover: Option<NhImageObj>,
    #[serde(default)]
    thumbnail: Option<serde_json::Value>,
    #[serde(default)]
    num_pages: u32,
    #[serde(default)]
    tags: Vec<NhTag>,
}

#[derive(Debug, Deserialize)]
struct NhImageObj {
    #[serde(default)]
    path: Option<String>,
}

#[derive(Debug, Deserialize)]
struct NhTitle {
    english: Option<String>,
    japanese: Option<String>,
    pretty: Option<String>,
}

#[derive(Debug, Deserialize)]
struct NhTag {
    #[serde(rename = "type", alias = "namespace")]
    tag_type: String,
    name: String,
}

#[derive(Debug, Deserialize)]
struct NhSearchResp {
    #[serde(default, alias = "results", alias = "galleries", alias = "data")]
    result: Vec<NhGallery>,
    #[serde(default)]
    total: usize,
}

pub fn parse_nhentai_gallery_json(json_str: &str) -> Result<FetchedMetadata, MetadataError> {
    let g: NhGallery =
        serde_json::from_str(json_str).map_err(|e| MetadataError::Parse(e.to_string()))?;
    Ok(convert_nh_gallery(g, "nhentai"))
}

pub fn parse_nhentai_search_page_json(
    json_str: &str,
    max_items: usize,
) -> Result<(Vec<FetchedMetadata>, usize), MetadataError> {
    let resp: NhSearchResp =
        serde_json::from_str(json_str).map_err(|e| MetadataError::Parse(e.to_string()))?;
    let total = resp.total.max(resp.result.len());
    let items = resp
        .result
        .into_iter()
        .take(max_items)
        .map(|g| convert_nh_gallery(g, "nhentai"))
        .collect();
    Ok((items, total))
}

pub fn parse_nhentai_search_json(
    json_str: &str,
    max_items: usize,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    let (items, _) = parse_nhentai_search_page_json(json_str, max_items)?;
    Ok(items)
}

fn convert_nh_gallery(g: NhGallery, source_name: &str) -> FetchedMetadata {
    let id_str = match &g.id {
        serde_json::Value::Number(n) => n.to_string(),
        serde_json::Value::String(s) => s.clone(),
        _ => String::new(),
    };

    let (pretty_opt, en_opt, jp_opt) = match g.title {
        Some(t) => (t.pretty, t.english, t.japanese),
        None => (None, g.english_title, g.japanese_title),
    };

    let title = pretty_opt
        .filter(|s| !s.trim().is_empty())
        .or_else(|| en_opt.clone().filter(|s| !s.trim().is_empty()))
        .or_else(|| jp_opt.clone().filter(|s| !s.trim().is_empty()))
        .unwrap_or_else(|| format!("Gallery #{id_str}"));
    let title_jp = jp_opt.unwrap_or_default();

    let cover_path = g
        .cover
        .and_then(|c| c.path)
        .or_else(|| match g.thumbnail {
            Some(serde_json::Value::String(s)) => Some(s),
            Some(serde_json::Value::Object(map)) => map
                .get("path")
                .and_then(|v| v.as_str())
                .map(ToString::to_string),
            _ => None,
        });
    let cover_url = if let Some(path) = cover_path.filter(|s| !s.trim().is_empty()) {
        if path.starts_with("http://") || path.starts_with("https://") {
            path
        } else {
            format!("https://t.nhentai.net/{}", path.trim_start_matches('/'))
        }
    } else {
        g.media_id
            .map(|mid| format!("https://t.nhentai.net/galleries/{mid}/cover.jpg"))
            .unwrap_or_default()
    };
    let source_url = format!("https://nhentai.net/g/{id_str}/");

    let mut language_badge = String::new();
    let mut tags = Vec::with_capacity(g.tags.len());
    for t in g.tags {
        let ns = TagNamespace::from_str_loose(&t.tag_type).unwrap_or(TagNamespace::Other);
        if ns == TagNamespace::Language {
            match t.name.to_ascii_lowercase().as_str() {
                "chinese" => language_badge = "中".to_string(),
                "english" if language_badge.is_empty() => language_badge = "英".to_string(),
                "japanese" if language_badge.is_empty() => language_badge = "日".to_string(),
                "korean" if language_badge.is_empty() => language_badge = "韓".to_string(),
                _ => {}
            }
        }
        tags.push(TagInput::new(ns, t.name));
    }

    // For `/api/v2/search` items (which only return `tag_ids`), infer language from title tags
    // so pre-hydration ranking still prefers the matching/Chinese edition.
    if language_badge.is_empty() {
        language_badge = infer_language_from_titles(en_opt.as_deref().unwrap_or(&title), &title_jp);
    }

    FetchedMetadata {
        title,
        title_jp,
        page_count: g.num_pages,
        cover_url,
        source_url,
        source_name: source_name.to_string(),
        language_badge,
        confidence: 50,
        tags,
    }
}

fn infer_language_from_titles(en_title: &str, jp_title: &str) -> String {
    let combined_low = en_title.to_ascii_lowercase();
    if combined_low.contains("[chinese]")
        || jp_title.contains("中国翻訳")
        || jp_title.contains("中国翻译")
        || jp_title.contains("中國翻譯")
        || jp_title.contains("漢化")
        || jp_title.contains("汉化")
        || en_title.contains("漢化")
        || en_title.contains("汉化")
    {
        return "中".to_string();
    }
    if combined_low.contains("[english]") || jp_title.contains("英訳") || jp_title.contains("英譯")
    {
        return "英".to_string();
    }
    if combined_low.contains("[korean]") || jp_title.contains("韓国") {
        return "韓".to_string();
    }
    if !jp_title.trim().is_empty() {
        return "日".to_string();
    }
    String::new()
}

#[derive(Debug, Deserialize)]
struct EhApiResp {
    #[serde(default)]
    gmetadata: Vec<EhGalleryMeta>,
}

#[derive(Debug, Deserialize)]
struct EhGalleryMeta {
    gid: u64,
    token: String,
    title: String,
    #[serde(default)]
    title_jpn: String,
    #[serde(default)]
    category: String,
    #[serde(default)]
    thumb: String,
    #[serde(default)]
    filecount: String,
    #[serde(default)]
    tags: Vec<String>,
    error: Option<String>,
}

pub fn parse_ehentai_gdata_json(json_str: &str) -> Result<FetchedMetadata, MetadataError> {
    let mut list = parse_ehentai_gdata_list_json(json_str)?;
    list.drain(..)
        .next()
        .ok_or_else(|| MetadataError::Parse("E-Hentai 回傳空的 gmetadata".to_string()))
}

pub fn parse_ehentai_gdata_list_json(json_str: &str) -> Result<Vec<FetchedMetadata>, MetadataError> {
    let resp: EhApiResp =
        serde_json::from_str(json_str).map_err(|e| MetadataError::Parse(e.to_string()))?;
    let total_len = resp.gmetadata.len();
    let mut out = Vec::with_capacity(total_len);

    for g in resp.gmetadata {
        if let Some(err) = g.error {
            if total_len == 1 {
                return Err(MetadataError::Http(format!("E-Hentai API 錯誤: {err}")));
            }
            continue;
        }
        let mut tags = Vec::with_capacity(g.tags.len() + 1);
        let mut language_badge = String::new();
        for raw in g.tags {
            if let Some((ns_s, val)) = raw.split_once(':') {
                let ns = TagNamespace::from_str_loose(ns_s).unwrap_or(TagNamespace::Other);
                if ns == TagNamespace::Language {
                    match val.to_ascii_lowercase().as_str() {
                        "chinese" => language_badge = "中".to_string(),
                        "english" if language_badge.is_empty() => language_badge = "英".to_string(),
                        "japanese" if language_badge.is_empty() => {
                            language_badge = "日".to_string()
                        }
                        "korean" if language_badge.is_empty() => language_badge = "韓".to_string(),
                        _ => {}
                    }
                }
                tags.push(TagInput::new(ns, val));
            } else {
                tags.push(TagInput::new(TagNamespace::Other, raw));
            }
        }
        if !g.category.trim().is_empty() {
            tags.push(TagInput::new(TagNamespace::Category, g.category));
        }
        let clean_title = unescape_html_entities(&g.title);
        let clean_title_jp = unescape_html_entities(&g.title_jpn);
        if language_badge.is_empty() {
            language_badge = infer_language_from_titles(&clean_title, &clean_title_jp);
        }
        out.push(FetchedMetadata {
            title: clean_title,
            title_jp: clean_title_jp,
            page_count: g.filecount.parse::<u32>().unwrap_or(0),
            cover_url: g.thumb,
            source_url: format!("https://e-hentai.org/g/{}/{}/", g.gid, g.token),
            source_name: "E-Hentai".to_string(),
            language_badge,
            confidence: 50,
            tags,
        });
    }
    Ok(out)
}

fn unescape_html_entities(input: &str) -> String {
    if !input.contains('&') {
        return input.to_string();
    }
    input
        .replace("&quot;", "\"")
        .replace("&#039;", "'")
        .replace("&#39;", "'")
        .replace("&apos;", "'")
        .replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

/// Extract unique `(gid, token)` gallery links from E-Hentai search/hash result HTML.
/// Recognizes full `e-hentai.org/g/...`, `exhentai.org/g/...`, and relative `href="/g/...` links.
pub fn parse_ehentai_links_from_html(html: &str, max_items: usize) -> Vec<(u64, String)> {
    let mut results = Vec::new();
    let mut seen = HashSet::new();

    for needle in ["e-hentai.org/g/", "exhentai.org/g/", "href=\"/g/", "href='/g/"] {
        let mut rest = html;
        while let Some(pos) = rest.find(needle) {
            rest = &rest[pos + needle.len()..];
            let mut segs = rest.split(['/', '"', '\'', ' ', '<', '>', '?']);
            if let (Some(gid_s), Some(tok_s)) = (segs.next(), segs.next())
                && let Ok(gid) = gid_s.parse::<u64>()
                && tok_s.len() >= 8
                && tok_s.len() <= 16
                && tok_s.chars().all(|c| c.is_ascii_hexdigit())
                && seen.insert(gid)
            {
                results.push((gid, tok_s.to_ascii_lowercase()));
                if results.len() >= max_items {
                    return results;
                }
            }
        }
    }
    results
}

/// Flexible JSON parser for user-defined third-party metadata endpoints.
pub fn parse_custom_source_json(
    json_str: &str,
    source_name: &str,
    max_items: usize,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    if let Ok(mut list) = parse_nhentai_search_json(json_str, max_items)
        && !list.is_empty()
    {
        for item in &mut list {
            item.source_name = source_name.to_string();
        }
        return Ok(list);
    }

    if let Ok(mut list) = parse_ehentai_gdata_list_json(json_str)
        && !list.is_empty()
    {
        for item in &mut list {
            item.source_name = source_name.to_string();
        }
        list.truncate(max_items);
        return Ok(list);
    }

    let root: serde_json::Value =
        serde_json::from_str(json_str).map_err(|e| MetadataError::Parse(e.to_string()))?;

    let items: Vec<&serde_json::Value> = if let Some(arr) = root.as_array() {
        arr.iter().collect()
    } else if let Some(obj) = root.as_object() {
        if let Some(arr) = obj
            .get("results")
            .or_else(|| obj.get("result"))
            .or_else(|| obj.get("items"))
            .or_else(|| obj.get("data"))
            .or_else(|| obj.get("galleries"))
            .and_then(|v| v.as_array())
        {
            arr.iter().collect()
        } else if obj.contains_key("title") {
            vec![&root]
        } else {
            Vec::new()
        }
    } else {
        Vec::new()
    };

    let mut out = Vec::new();
    for val in items.into_iter().take(max_items) {
        let Some(obj) = val.as_object() else {
            continue;
        };
        let title = extract_string_field(obj, &["title", "name"]).unwrap_or_default();
        if title.is_empty() {
            continue;
        }
        let title_jp =
            extract_string_field(obj, &["title_jp", "title_jpn", "subtitle", "japanese"])
                .unwrap_or_default();
        let page_count = obj
            .get("page_count")
            .or_else(|| obj.get("pages"))
            .or_else(|| obj.get("num_pages"))
            .and_then(|v| {
                v.as_u64()
                    .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
            })
            .unwrap_or(0) as u32;
        let source_url =
            extract_string_field(obj, &["source_url", "url", "link"]).unwrap_or_default();
        let cover_url =
            extract_string_field(obj, &["cover_url", "cover", "thumb"]).unwrap_or_default();

        let mut tags = Vec::new();
        let mut language_badge = String::new();
        if let Some(tag_arr) = obj.get("tags").and_then(|v| v.as_array()) {
            for t in tag_arr {
                if let Some(s) = t.as_str() {
                    let (ns, name) = if let Some((ns_s, val)) = s.split_once(':') {
                        (
                            TagNamespace::from_str_loose(ns_s).unwrap_or(TagNamespace::Mixed),
                            val,
                        )
                    } else {
                        (TagNamespace::Mixed, s)
                    };
                    if ns == TagNamespace::Language && name.eq_ignore_ascii_case("chinese") {
                        language_badge = "中".to_string();
                    }
                    tags.push(TagInput::new(ns, name));
                } else if let Some(tobj) = t.as_object()
                    && let Some(name) = extract_string_field(tobj, &["name", "tag"])
                {
                    let ns_s =
                        extract_string_field(tobj, &["namespace", "type"]).unwrap_or_default();
                    let ns = TagNamespace::from_str_loose(&ns_s).unwrap_or(TagNamespace::Mixed);
                    if ns == TagNamespace::Language && name.eq_ignore_ascii_case("chinese") {
                        language_badge = "中".to_string();
                    }
                    tags.push(TagInput::new(ns, name));
                }
            }
        }

        out.push(FetchedMetadata {
            title,
            title_jp,
            page_count,
            cover_url,
            source_url,
            source_name: source_name.to_string(),
            language_badge,
            confidence: 50,
            tags,
        });
    }

    Ok(out)
}

fn extract_string_field(
    obj: &serde_json::Map<String, serde_json::Value>,
    keys: &[&str],
) -> Option<String> {
    for k in keys {
        if let Some(v) = obj.get(*k) {
            if let Some(s) = v.as_str()
                && !s.trim().is_empty()
            {
                return Some(s.trim().to_string());
            }
            if let Some(nested) = v.as_object()
                && let Some(pretty) = nested
                    .get("pretty")
                    .or_else(|| nested.get("english"))
                    .or_else(|| nested.get("japanese"))
                    .and_then(|s| s.as_str())
                && !pretty.trim().is_empty()
            {
                return Some(pretty.trim().to_string());
            }
        }
    }
    None
}

fn percent_encode_query(input: &str) -> String {
    let mut out = String::with_capacity(input.len() * 2);
    for b in input.bytes() {
        match b {
            b'A'..=b'Z' | b'a'..=b'z' | b'0'..=b'9' | b'-' | b'_' | b'.' | b'~' => {
                out.push(b as char);
            }
            b' ' => out.push('+'),
            other => {
                use std::fmt::Write as _;
                let _ = write!(&mut out, "%{other:02X}");
            }
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_nhentai_and_ehentai_references() {
        assert_eq!(
            parse_online_reference("706044").unwrap(),
            OnlineReference::Nhentai { id: 706044 }
        );
        assert_eq!(
            parse_online_reference("https://nhentai.net/g/706044/").unwrap(),
            OnlineReference::Nhentai { id: 706044 }
        );
        assert_eq!(
            extract_nhentai_id("https://nhentai.net/g/706044/").as_deref(),
            Some("706044")
        );
        assert_eq!(
            parse_online_reference("https://e-hentai.org/g/2345678/a1b2c3d4e5/").unwrap(),
            OnlineReference::EHentai {
                gid: 2345678,
                token: "a1b2c3d4e5".to_string()
            }
        );
        assert!(parse_online_reference("not-a-valid-url").is_err());
    }

    #[test]
    fn formats_api_key_headers_and_cleans_smart_queries() {
        assert_eq!(format_auth_header("nh_abc123"), "Key nh_abc123");
        assert_eq!(format_auth_header("Bearer tok_xyz"), "Bearer tok_xyz");
        assert_eq!(format_auth_header("Key already_key"), "Key already_key");

        let qs = build_smart_queries(
            "変幻装姫シャインミラージュ 砕かれるプライド - 变幻装姬闪耀幻影 [汉化]",
            &["でいぶいーと".to_string()],
        );
        assert_eq!(qs[0], "変幻装姫シャインミラージュ 砕かれるプライド でいぶいーと");
        assert_eq!(qs[1], "変幻装姫シャインミラージュ 砕かれるプライド");
        assert!(qs.iter().any(|q| q == "变幻装姬闪耀幻影"));

        // Preserves in-title `【センシティブな】` while also generating unbracketed fallback
        let qs_inner = build_smart_queries("推しの【センシティブな】本。", &["鏡植草".to_string()]);
        assert_eq!(qs_inner[0], "推しの【センシティブな】本。 鏡植草");
        assert_eq!(qs_inner[1], "推しの【センシティブな】本。");
        assert!(qs_inner.iter().any(|q| q == "推しの センシティブな 本。"));

        // Generates series stem without trailing volume digit
        let qs_vol = build_smart_queries("にじエロトラップダンジョン部5", &["鏡植草".to_string()]);
        assert!(qs_vol.iter().any(|q| q == "にじエロトラップダンジョン部"));
    }

    #[test]
    fn parses_nhentai_v2_search_flat_schema_and_v2_full_gallery() {
        // Real `/api/v2/search` flat response format
        let nh_v2_search = r#"{
            "result": [{
                "id": 621923,
                "media_id": "3730635",
                "english_title": "[30min-5000yen (Kagami Uekusa)] Niji Ero Trap Dungeon-bu 5 (Inui Toko) [English] [Digital]",
                "japanese_title": "[30分5000円ポッキリ (鏡植草)] にじエロトラップダンジョン部5 (戌亥とこ) [英訳] [DL版]",
                "thumbnail": "galleries/3730635/thumb.webp",
                "num_pages": 35,
                "tag_ids": [2937, 6343]
            }],
            "num_pages": 1,
            "per_page": 25,
            "total": 1
        }"#;
        let search_list = parse_nhentai_search_json(nh_v2_search, 25).unwrap();
        assert_eq!(search_list.len(), 1);
        assert_eq!(search_list[0].source_url, "https://nhentai.net/g/621923/");
        assert_eq!(
            search_list[0].cover_url,
            "https://t.nhentai.net/galleries/3730635/thumb.webp"
        );
        assert_eq!(search_list[0].language_badge, "英");
        assert_eq!(search_list[0].page_count, 35);

        let score = score_candidate_detailed(
            &search_list[0],
            &MatchContext {
                local_title_norm: &normalize_title("にじエロトラップダンジョン部5"),
                local_pages: 35,
                local_artists: &["鏡植草".to_string()],
                local_lang: "中",
                hash_matched: false,
            },
        );
        assert!(
            score >= 95,
            "exact jp title + exact pages + artist in title should score high: {score}"
        );

        // Full `/api/v2/galleries/{id}` nested response format
        let nh_v2_detail = r#"{
            "id": 706044,
            "media_id": "4404816",
            "title": {
                "english": "[Unahouse (Unacchi)] Kanzen Haiboku",
                "japanese": "完全敗北。",
                "pretty": "Kanzen Haiboku"
            },
            "cover": { "path": "galleries/4404816/cover.webp", "width": 350, "height": 486 },
            "num_pages": 35,
            "tags": [
                { "type": "artist", "name": "unacchi" },
                { "type": "group", "name": "unahouse" },
                { "type": "language", "name": "chinese" },
                { "type": "tag", "name": "big breasts" }
            ]
        }"#;
        let full = parse_nhentai_gallery_json(nh_v2_detail).unwrap();
        assert_eq!(full.title, "Kanzen Haiboku");
        assert_eq!(full.cover_url, "https://t.nhentai.net/galleries/4404816/cover.webp");
        assert_eq!(full.language_badge, "中");
        assert_eq!(full.tags.len(), 4);
    }

    #[test]
    fn scores_sha1_hash_hits_with_high_confidence_and_prefers_matching_pages_and_chinese() {
        let eh_jp = FetchedMetadata {
            title: "[30min-5000yen (Kagami Uekusa)] Oshi no Sensitive na Hon".to_string(),
            title_jp: String::new(),
            page_count: 21,
            cover_url: String::new(),
            source_url: "https://e-hentai.org/g/1001/abcdef1234/".to_string(),
            source_name: "E-Hentai".to_string(),
            language_badge: "日".to_string(),
            confidence: 0,
            tags: Vec::new(),
        };
        let eh_zh = FetchedMetadata {
            language_badge: "中".to_string(),
            source_url: "https://e-hentai.org/g/1002/abcdef5678/".to_string(),
            ..eh_jp.clone()
        };
        let eh_wrong_pages = FetchedMetadata {
            page_count: 45,
            source_url: "https://e-hentai.org/g/1003/abcdef9999/".to_string(),
            ..eh_zh.clone()
        };

        // Even when local title is completely different/Chinese/truncated, SHA-1 hit must be >= 75!
        let ctx = MatchContext {
            local_title_norm: "完全不同的中文譯名",
            local_pages: 21,
            local_artists: &[],
            local_lang: "中",
            hash_matched: true,
        };
        let s_jp = score_candidate_detailed(&eh_jp, &ctx);
        let s_zh = score_candidate_detailed(&eh_zh, &ctx);
        let s_wrong_p = score_candidate_detailed(&eh_wrong_pages, &ctx);

        assert!(s_jp >= 75, "SHA-1 hash match floor must be >= 75, got {s_jp}");
        assert!(s_zh > s_jp, "Chinese match ({s_zh}) must outrank JP ({s_jp}) when pages equal");
        assert!(
            s_zh > s_wrong_p,
            "Exact page count ({s_zh}) must outrank mismatched pages ({s_wrong_p})"
        );
    }

    #[test]
    fn parses_nhentai_v1_v2_ehentai_and_custom_third_party_json() {
        let nh_v1 = r#"{
            "results": [{
                "id": 706044,
                "media_id": "3123456",
                "title": { "english": "[Unahouse (Unacchi)] Kanzen Haiboku", "japanese": "完全敗北。", "pretty": "Kanzen Haiboku" },
                "num_pages": 35,
                "tags": [
                    { "type": "artist", "name": "unacchi" },
                    { "type": "group", "name": "unahouse" },
                    { "type": "language", "name": "chinese" },
                    { "type": "tag", "name": "big breasts" }
                ]
            }]
        }"#;
        let list = parse_nhentai_search_json(nh_v1, 3).unwrap();
        assert_eq!(list.len(), 1);
        assert_eq!(list[0].title, "Kanzen Haiboku");
        assert_eq!(list[0].page_count, 35);
        assert_eq!(list[0].language_badge, "中");

        let score = score_candidate(&list[0], "kanzenhaiboku", 35, &["unacchi".to_string()]);
        assert!(score >= 85, "exact title+pages+artist should score high: {score}");

        let eh_html = r#"<a href="https://e-hentai.org/g/2987654/a1b2c3d4e5/">Book 1</a>
                         <a href="https://e-hentai.org/g/2987654/a1b2c3d4e5/">Dup</a>
                         <a href="/g/1112223/ff00aa11bb/">Book 2</a>"#;
        let links = parse_ehentai_links_from_html(eh_html, 5);
        assert_eq!(
            links,
            vec![
                (2987654, "a1b2c3d4e5".to_string()),
                (1112223, "ff00aa11bb".to_string())
            ]
        );

        let eh_gdata = r#"{
            "gmetadata": [{
                "gid": 3313982,
                "token": "2f30945c20",
                "title": "(C101) [ACTIVA] &quot;Title&quot; &amp; More",
                "title_jpn": "タイトル",
                "category": "Doujinshi",
                "thumb": "https://ehgt.org/t.jpg",
                "filecount": "44",
                "tags": ["language:chinese", "artist:smac"]
            }]
        }"#;
        let eh_parsed = parse_ehentai_gdata_json(eh_gdata).unwrap();
        assert_eq!(eh_parsed.title, "(C101) [ACTIVA] \"Title\" & More");
        assert_eq!(eh_parsed.language_badge, "中");

        let custom = r#"{
            "items": [{
                "title": "Third Party Book",
                "title_jp": "サードパーティ本",
                "pages": 42,
                "url": "https://mirror.example/g/42",
                "tags": ["female:glasses", "artist:sample_artist", "language:chinese"]
            }]
        }"#;
        let custom_list = parse_custom_source_json(custom, "MyMirror", 3).unwrap();
        assert_eq!(custom_list.len(), 1);
        assert_eq!(custom_list[0].source_name, "MyMirror");
        assert_eq!(custom_list[0].page_count, 42);
        assert_eq!(custom_list[0].language_badge, "中");
        assert!(custom_list[0]
            .tags
            .iter()
            .any(|t| t.namespace == TagNamespace::Female && t.name == "glasses"));
    }

    #[test]
    fn build_agent_uses_native_tls_and_https_handshake_does_not_panic() {
        let (cfg, _) = build_agent_config(ProxyMode::Direct, None, HTTP_TIMEOUT)
            .expect("default agent config must build");
        assert_eq!(
            cfg.tls_config().provider(),
            ureq::tls::TlsProvider::NativeTls,
            "ureq must explicitly use NativeTls when rustls feature is disabled"
        );
        assert!(matches!(
            cfg.tls_config().root_certs(),
            ureq::tls::RootCerts::PlatformVerifier
        ));

        let http_cfg =
            OnlineFetchConfig::from_settings("", ProxyMode::Custom, "http://127.0.0.1:7890");
        let socks_cfg =
            OnlineFetchConfig::from_settings("", ProxyMode::Custom, "socks5://127.0.0.1:1080");
        let bad_cfg = OnlineFetchConfig::from_settings("", ProxyMode::Custom, "://bad-proxy-url");
        assert!(build_agent(&http_cfg).is_ok());
        assert!(build_agent(&socks_cfg).is_ok());
        assert!(build_agent(&bad_cfg).is_err());

        let listener =
            std::net::TcpListener::bind("127.0.0.1:0").expect("bind local test listener");
        let port = listener.local_addr().unwrap().port();
        let accept_thread = std::thread::spawn(move || {
            let _ = listener.accept();
        });

        let direct_cfg = OnlineFetchConfig::from_settings("", ProxyMode::Direct, "");
        let agent = build_agent(&direct_cfg).expect("build_agent(Direct) must succeed");
        let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            agent
                .get(&format!("https://127.0.0.1:{port}/api/v2/search?query=test"))
                .call()
        }));
        let _ = accept_thread.join();

        let call_res = result.expect("HTTPS request via NativeTls must never panic");
        assert!(
            call_res.is_err(),
            "connection to immediate-close local TCP listener must return clean Err"
        );
    }

    #[test]
    fn sleep_cancelable_exits_immediately_when_flag_is_set() {
        let cancel = AtomicBool::new(true);
        let started = Instant::now();
        let completed = sleep_cancelable(Duration::from_secs(10), Some(&cancel));
        assert!(!completed);
        assert!(
            started.elapsed() < Duration::from_millis(500),
            "cancelled backoff sleep must return immediately"
        );
    }

    #[test]
    fn sanitizes_nhentai_hyphens_builds_artist_page_queries_and_blocks_false_positives() {
        // Hyphen `-Sleeping` must NOT be sent raw as a nhentai exclusion operator
        assert_eq!(
            sanitize_nhentai_text_query("Victim Girls 14 -Sleeping Beauties-"),
            "Victim Girls 14 Sleeping Beauties"
        );
        assert_eq!(
            sanitize_nhentai_text_query("らぶりーあいなちゃん❤❤❤"),
            "らぶりーあいなちゃん"
        );

        let mut aliases = ArtistAliasMap::default();
        aliases
            .artist_aliases
            .insert("ごまゴリラ".to_string(), vec!["goma gorilla".to_string()]);
        aliases
            .group_aliases
            .insert("黒ごま製造工場".to_string(), vec!["kurogoma seizou koujou".to_string()]);

        let sqs = build_nhentai_structured_queries(
            &["ごまゴリラ".to_string(), "黒ごま製造工場".to_string()],
            Some(&aliases),
            62,
        );
        assert_eq!(sqs[0], "artist:\"goma gorilla\" pages:>=57 pages:<=67");
        assert_eq!(sqs[1], "group:\"kurogoma seizou koujou\" pages:>=57 pages:<=67");

        // False-positive guard: same artist + exact same page count, different title MUST be <= 45
        let wrong_book = FetchedMetadata {
            title: "[Kurogoma Seizou Koujou (Goma Gorilla)] Shiriana Benjo Kai [Chinese]".to_string(),
            title_jp: "[黒ごま製造工場 (ごまゴリラ)] 尻穴便女 壊 [中国翻訳]".to_string(),
            page_count: 62,
            cover_url: String::new(),
            source_url: "https://nhentai.net/g/541857/".to_string(),
            source_name: "nhentai".to_string(),
            language_badge: "中".to_string(),
            confidence: 0,
            tags: Vec::new(),
        };
        let right_book = FetchedMetadata {
            title: "[Kurogoma Seizou Koujou (Goma Gorilla)] Fukujuu OL [Chinese]".to_string(),
            title_jp: "[黒ごま製造工場 (ごまゴリラ)] 服従OL [中国翻訳] [無修正]".to_string(),
            page_count: 64,
            source_url: "https://nhentai.net/g/639524/".to_string(),
            ..wrong_book.clone()
        };

        let ctx = MatchContext {
            local_title_norm: &normalize_title("服従OL"),
            local_pages: 62,
            local_artists: &aliases.expand_artists(&["ごまゴリラ".to_string()]),
            local_lang: "中",
            hash_matched: false,
        };
        let wrong_score = score_candidate_detailed(&wrong_book, &ctx);
        let right_score = score_candidate_detailed(&right_book, &ctx);
        assert!(
            wrong_score <= 45,
            "different title by same artist with same pages must be capped <= 45, got {wrong_score}"
        );
        assert!(
            right_score >= 95,
            "exact title match via artist+pages query must score >= 95, got {right_score}"
        );

        // Censored character resilience (`おま●こ...` vs `おまんこ...`)
        let censored_cand = FetchedMetadata {
            title: "Omanko ni wa Katenakatta yo".to_string(),
            title_jp: "[百々ふぐり (しんどう)] おまんこには勝てなかったよ".to_string(),
            page_count: 24,
            cover_url: String::new(),
            source_url: "https://nhentai.net/g/155555/".to_string(),
            source_name: "nhentai".to_string(),
            language_badge: "中".to_string(),
            confidence: 0,
            tags: Vec::new(),
        };
        let s_censored = score_candidate_detailed(
            &censored_cand,
            &MatchContext {
                local_title_norm: &normalize_title("おま●こには勝てなかったよ"),
                local_pages: 24,
                local_artists: &["しんどう".to_string()],
                local_lang: "中",
                hash_matched: false,
            },
        );
        assert!(
            s_censored >= 80,
            "censored symbol variant should match cleanly: {s_censored}"
        );
    }
}
