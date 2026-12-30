//! Query building, reference URL parsing, sanitization, and percent-encoding.

use super::{ArtistAliasMap, OnlineReference, is_usable_ascii_artist, push_unique_ci};
use crate::error::MetadataError;
use crate::metadata::filename_parser::{extract_title_preserving_inner_brackets, is_cjk};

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

/// Format user-supplied API key into an `Authorization` header value, stripping control chars.
pub fn format_auth_header(raw_key: &str) -> String {
    let clean: String = raw_key
        .trim()
        .chars()
        .filter(|c| !c.is_ascii_control())
        .collect();
    let low = clean.to_ascii_lowercase();
    if low.starts_with("key ") || low.starts_with("bearer ") || low.starts_with("token ") {
        clean
    } else {
        format!("Key {clean}")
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

    if let Some(id_str) = extract_nhentai_id(trimmed)
        && let Ok(id) = id_str.parse::<u64>()
    {
        return Ok(OnlineReference::Nhentai { id });
    }

    if let Some(eh_ref) = parse_ehentai_reference(trimmed) {
        return Ok(eh_ref);
    }

    Err(MetadataError::InvalidReference(format!(
        "無法識別的網址或代碼：{trimmed}"
    )))
}

fn parse_ehentai_reference(trimmed: &str) -> Option<OnlineReference> {
    let low = trimmed.to_ascii_lowercase();
    if !(low.contains("e-hentai.org") || low.contains("exhentai.org")) {
        return None;
    }
    let pos = low.find("/g/")?;
    let mut parts = trimmed[pos + 3..].split('/').filter(|s| !s.is_empty());
    let (gid_s, token_s) = (parts.next()?, parts.next()?);
    let gid = gid_s.parse::<u64>().ok()?;
    if token_s.len() < 8 || !token_s.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some(OnlineReference::EHentai {
        gid,
        token: token_s.to_ascii_lowercase(),
    })
}

/// Build prioritized search queries while preserving meaningful in-title brackets
/// (such as `推しの【センシティブな】本。`), handling bilingual separators (`|`, `｜`, ` - `, ` _ `),
/// and adding series-stem and artist/circle fallbacks.
pub fn build_smart_queries(title: &str, artists: &[String]) -> Vec<String> {
    let (core, secondary_half) = split_and_clean_search_title(title);
    let primary_artist = artists.first().map(|s| s.trim()).filter(|s| !s.is_empty());
    let secondary_artist = artists.get(1).map(|s| s.trim()).filter(|s| !s.is_empty());

    let mut queries = Vec::new();
    if let Some(artist) = primary_artist
        && !core.is_empty()
    {
        push_unique_ci(&mut queries, format!("{core} {artist}"));
    }
    if !core.is_empty() {
        push_unique_ci(&mut queries, core.clone());
    }

    append_stem_and_variant_queries(&core, &mut queries);

    if let Some(alt) = secondary_half
        && alt.chars().count() >= 3
    {
        push_unique_ci(&mut queries, alt);
    }
    if let Some(alt_artist) = secondary_artist
        && !core.is_empty()
        && queries.len() < 4
    {
        push_unique_ci(&mut queries, format!("{core} {alt_artist}"));
    }

    let raw_trimmed = title.trim();
    if queries.is_empty() && !raw_trimmed.is_empty() {
        push_unique_ci(&mut queries, raw_trimmed.to_string());
    }
    queries.truncate(4);
    queries
}

fn append_stem_and_variant_queries(core: &str, queries: &mut Vec<String>) {
    let split_mixed = insert_cjk_ascii_spaces(core);
    if !split_mixed.is_empty() && split_mixed != core {
        push_unique_ci(queries, split_mixed);
    }
    if let Some(series_stem) = strip_trailing_volume_marker(core) {
        push_unique_ci(queries, series_stem);
    }
    if let Some(main_head) = strip_subtitle_tail(core) {
        push_unique_ci(queries, main_head.clone());
        if let Some(head_series) = strip_trailing_volume_marker(&main_head) {
            push_unique_ci(queries, head_series);
        }
    }
    if let Some(short_head) = extract_long_title_head_clause(core) {
        push_unique_ci(queries, short_head);
    }
    let unbracketed = replace_inner_brackets_with_spaces(core);
    if !unbracketed.is_empty() && unbracketed != core {
        push_unique_ci(queries, unbracketed);
    }
}

/// Sanitize a free-text query before sending to nhentai `/api/v2/search`.
/// Critically replaces `-` so nhentai does NOT interpret `-word` as an exclusion operator,
/// and inserts spaces at CJK<->ASCII boundaries (e.g. `東方陵辱14` -> `東方陵辱 14`) so
/// nhentai's search index matches CJK titles glued to numbers/letters.
pub fn sanitize_nhentai_text_query(raw: &str) -> String {
    let cleaned: String = raw
        .chars()
        .map(|c| match c {
            '-' | '_' | '～' | '~' | '―' | '─' | '❤' | '♥' | '♡' | '★' | '☆' | '♪' | '♂' | '♀'
            | '○' | '〇' | '●' | '…' | '・' | '·' => ' ',
            other => other,
        })
        .collect();
    insert_cjk_ascii_spaces(&cleaned)
}

pub(super) fn build_pages_clause(local_pages: u32) -> Option<String> {
    if local_pages == 0 {
        return None;
    }
    let tol = if local_pages >= 60 { 5 } else { 4 };
    let lo = local_pages.saturating_sub(tol).max(1);
    let hi = local_pages.saturating_add(tol);
    Some(format!("pages:>={lo} pages:<={hi}"))
}

/// Build structured nhentai tag + page-range queries (`artist:"..." pages:>=lo pages:<=hi`)
/// that bypass nhentai's CJK full-text tokenization flaws.
pub fn build_nhentai_structured_queries(
    artists: &[String],
    aliases: Option<&ArtistAliasMap>,
    local_pages: u32,
) -> Vec<String> {
    if artists.is_empty() {
        return Vec::new();
    }
    let Some(pages_clause) = build_pages_clause(local_pages) else {
        return Vec::new();
    };

    let mut out = Vec::new();
    for (ns, term) in resolve_structured_artist_terms(artists, aliases) {
        let q = format!("{} {pages_clause}", format_nh_tag_filter(ns, &term));
        push_unique_ci(&mut out, q);
    }

    if out.is_empty()
        && let Some(first) = artists.first()
    {
        let clean = sanitize_nhentai_text_query(first);
        if clean.chars().count() >= 2 {
            push_unique_ci(&mut out, format!("{clean} {pages_clause}"));
        }
    }

    out.truncate(2);
    out
}

fn resolve_structured_artist_terms(
    artists: &[String],
    aliases: Option<&ArtistAliasMap>,
) -> Vec<(&'static str, String)> {
    let mut terms = Vec::new();
    if let Some(map) = aliases {
        for romaji_artist in map.resolve_romaji_artists(artists).into_iter().take(2) {
            terms.push(("artist", romaji_artist));
        }
        if let Some(romaji_group) = map.resolve_romaji_groups(artists).into_iter().next() {
            terms.push(("group", romaji_group));
        }
        return terms;
    }

    for name in artists {
        let trimmed = name.trim();
        if is_usable_ascii_artist(trimmed) {
            terms.push(("artist", trimmed.to_ascii_lowercase()));
            if terms.len() >= 2 {
                break;
            }
        }
    }
    terms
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

/// For very long titles with space-separated subtitles (e.g. `東方陵辱29 でっち上げ記事で...`
/// or `レンタル種付けおじさん 1 27歳処女が...`), extract the concise leading work title.
fn extract_long_title_head_clause(title: &str) -> Option<String> {
    if title.chars().count() < 16 {
        return None;
    }
    let (head, _) = title.split_once(char::is_whitespace)?;
    let clean = head.trim();
    if clean.chars().count() >= 4 && clean.len() + 4 < title.len() {
        Some(clean.to_string())
    } else {
        None
    }
}

fn insert_cjk_ascii_spaces(s: &str) -> String {
    let mut out = String::with_capacity(s.len() + 8);
    let mut prev_is_cjk: Option<bool> = None;
    for ch in s.chars() {
        let cjk = is_cjk(ch);
        let ascii_alnum = ch.is_ascii_alphanumeric();
        if cjk || ascii_alnum {
            if let Some(prev) = prev_is_cjk
                && prev != cjk
            {
                out.push(' ');
            }
            prev_is_cjk = Some(cjk);
        } else {
            prev_is_cjk = None;
        }
        out.push(ch);
    }
    collapse_whitespace(&out)
}

pub(super) fn split_and_clean_search_title(raw: &str) -> (String, Option<String>) {
    let body = extract_title_preserving_inner_brackets(raw);
    let (first, second) = body
        .split_once('|')
        .or_else(|| body.split_once('｜'))
        .or_else(|| body.split_once(" - "))
        .or_else(|| body.split_once(" _ "))
        .map_or((body.as_str(), None), |(a, b)| (a, Some(b)));

    let clean_primary = collapse_whitespace(first);
    let clean_secondary = second
        .map(extract_title_preserving_inner_brackets)
        .map(|s| collapse_whitespace(&s))
        .filter(|s| !s.is_empty() && s != &clean_primary);

    (clean_primary, clean_secondary)
}

fn strip_trailing_volume_marker(title: &str) -> Option<String> {
    let trimmed = title.trim();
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

pub(super) fn percent_encode_query(input: &str) -> String {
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
