//! Tier 0 zero-latency doujinshi filename parser & EPUB OPF metadata fusion.
//!
//! Recognizes mainstream naming conventions such as:
//! `(C103) [Circle (Artist)] Title (Parody) [Chinese] [Uncensored] [DL版]`

mod classifiers;
mod tokenizer;

#[cfg(test)]
mod tests;

pub(crate) use classifiers::is_noise_or_flag_bracket;
pub(crate) use tokenizer::is_cjk;

use crate::archive::EmbeddedMeta;
use crate::model::{TagInput, TagNamespace};
use classifiers::{classify_flag_tag, looks_like_event};
use tokenizer::{
    BracketKind, RemainderSeg, assemble_body_title, dedup_tags, is_round_open, is_square_open,
    parse_circle_and_artists, peel_trailing_metadata, read_balanced_family, skip_ws,
    strip_known_extension, to_halfwidth_ascii, tokenize_remainder,
};

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ParsedFilenameMeta {
    pub title: String,
    pub title_jp: String,
    pub title_norm: String,
    pub event: Option<String>,
    pub group: Option<String>,
    pub artists: Vec<String>,
    pub parody: Option<String>,
    pub language_badge: String,
    pub tags: Vec<TagInput>,
}

struct LeadingHeaderScan {
    body_start: usize,
    event: Option<String>,
    group: Option<String>,
    artists: Vec<String>,
    flag_tokens: Vec<String>,
}

/// Normalize a title for Tier 1/2 matching (strip outer header/trailing bracket tags,
/// punctuation, whitespace, lowercase; preserve inner text of non-noise in-title brackets).
pub fn normalize_title(raw: &str) -> String {
    let core = extract_title_preserving_inner_brackets(raw);
    let mut out = String::with_capacity(core.len());
    for ch in core.chars() {
        let c = to_halfwidth_ascii(ch);
        if c.is_alphanumeric() || is_cjk(c) {
            for lc in c.to_lowercase() {
                out.push(lc);
            }
        }
    }
    out
}

/// Extract the clean core title from a raw doujinshi filename/title string,
/// stripping leading header tokens and trailing metadata brackets while preserving
/// meaningful brackets inside the title body (such as `推しの【センシティブな】本。`).
pub fn extract_title_preserving_inner_brackets(raw: &str) -> String {
    let stem = strip_known_extension(raw.trim());
    let scan = scan_leading_headers(stem, false);
    let remainder = &stem[scan.body_start..];
    let mut segments = tokenize_remainder(remainder);
    peel_trailing_metadata(&mut segments);
    let title = assemble_body_title(&segments, None, None);
    if title.is_empty() {
        stem.trim().to_string()
    } else {
        title
    }
}

/// Parse a book filename stem (with or without extension) into structured Tier 0 metadata.
pub fn parse_doujin_filename(raw_filename: &str) -> ParsedFilenameMeta {
    let stem = strip_known_extension(raw_filename.trim());
    let scan = scan_leading_headers(stem, true);

    let mut tags: Vec<TagInput> = Vec::new();
    let mut language_badge = String::new();
    for flag in &scan.flag_tokens {
        classify_flag_tag(flag, &mut tags, &mut language_badge);
    }

    let remainder = &stem[scan.body_start..];
    let mut segments = tokenize_remainder(remainder);
    let peeled = peel_trailing_metadata(&mut segments);

    let mut trailing_parens: Vec<String> = Vec::new();
    let mut trailing_brackets: Vec<String> = Vec::new();
    let mut title = assemble_body_title(
        &segments,
        Some(&mut trailing_parens),
        Some(&mut trailing_brackets),
    );
    if title.is_empty() {
        title = stem.trim().to_string();
    }

    for seg in peeled {
        match seg {
            RemainderSeg::Paren { inner, .. } => trailing_parens.push(inner),
            RemainderSeg::Bracket { inner, .. } => trailing_brackets.push(inner),
            RemainderSeg::Text(_) => {}
        }
    }

    let parody = collect_trailing_meta(
        &trailing_parens,
        &trailing_brackets,
        &mut tags,
        &mut language_badge,
    );
    append_header_tags(&scan, &mut tags);
    dedup_tags(&mut tags);
    let title_norm = normalize_title(&title);

    ParsedFilenameMeta {
        title,
        title_jp: String::new(),
        title_norm,
        event: scan.event,
        group: scan.group,
        artists: scan.artists,
        parody,
        language_badge,
        tags,
    }
}

/// Fuse EPUB `.opf` embedded metadata with filename-parsed Tier 0 metadata.
pub fn fuse_with_embedded_meta(
    mut parsed: ParsedFilenameMeta,
    embedded: Option<&EmbeddedMeta>,
) -> ParsedFilenameMeta {
    let Some(meta) = embedded else {
        return parsed;
    };

    if let Some(opf_title) = meta
        .title
        .as_deref()
        .map(str::trim)
        .filter(|s| !s.is_empty())
    {
        parsed.title = opf_title.to_string();
        parsed.title_norm = normalize_title(opf_title);
    }

    for creator in meta
        .creators
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        if !parsed
            .artists
            .iter()
            .any(|a| a.eq_ignore_ascii_case(creator))
        {
            parsed.artists.push(creator.to_string());
        }
        parsed
            .tags
            .push(TagInput::new(TagNamespace::Artist, creator));
    }

    if let Some(lang) = meta.language.as_deref() {
        apply_opf_language(lang, &mut parsed);
    }

    for subj in meta
        .subjects
        .iter()
        .map(|s| s.trim())
        .filter(|s| !s.is_empty())
    {
        parsed.tags.push(TagInput::new(TagNamespace::Other, subj));
    }

    dedup_tags(&mut parsed.tags);
    parsed
}

fn scan_leading_headers(stem: &str, capture_details: bool) -> LeadingHeaderScan {
    let mut pos = 0usize;
    let mut seen_event = false;
    let mut seen_author = false;
    let mut out = LeadingHeaderScan {
        body_start: 0,
        event: None,
        group: None,
        artists: Vec::new(),
        flag_tokens: Vec::new(),
    };

    while pos < stem.len() {
        pos = skip_ws(stem, pos);
        let Some(ch) = stem[pos..].chars().next() else {
            break;
        };
        let next = if is_round_open(ch) {
            try_consume_leading_round(stem, pos, &mut seen_event, capture_details, &mut out)
        } else if is_square_open(ch) {
            try_consume_leading_square(stem, pos, &mut seen_author, capture_details, &mut out)
        } else {
            None
        };
        let Some(after) = next else {
            break;
        };
        pos = after;
    }

    out.body_start = pos;
    out
}

fn try_consume_leading_round(
    stem: &str,
    pos: usize,
    seen_event: &mut bool,
    capture_details: bool,
    out: &mut LeadingHeaderScan,
) -> Option<usize> {
    let (inner, next_pos) = read_balanced_family(stem, pos, BracketKind::Round)?;
    let trimmed = inner.trim();
    let after = skip_ws(stem, next_pos);
    if is_noise_or_flag_bracket(trimmed) {
        if capture_details {
            out.flag_tokens.push(trimmed.to_string());
        }
        return Some(after);
    }
    let next_is_square = stem[after..].chars().next().is_some_and(is_square_open);
    if !*seen_event && (next_is_square || looks_like_event(trimmed)) {
        *seen_event = true;
        if capture_details && !trimmed.is_empty() {
            out.event = Some(trimmed.to_string());
        }
        return Some(after);
    }
    None
}

fn try_consume_leading_square(
    stem: &str,
    pos: usize,
    seen_author: &mut bool,
    capture_details: bool,
    out: &mut LeadingHeaderScan,
) -> Option<usize> {
    let (inner, next_pos) = read_balanced_family(stem, pos, BracketKind::Square)?;
    let trimmed = inner.trim();
    let after = skip_ws(stem, next_pos);
    if is_noise_or_flag_bracket(trimmed) {
        if capture_details {
            out.flag_tokens.push(trimmed.to_string());
        }
        return Some(after);
    }
    if !*seen_author && after < stem.len() {
        *seen_author = true;
        if capture_details {
            let (g, a) = parse_circle_and_artists(trimmed);
            out.group = g;
            out.artists = a;
        }
        return Some(after);
    }
    None
}

fn collect_trailing_meta(
    trailing_parens: &[String],
    trailing_brackets: &[String],
    tags: &mut Vec<TagInput>,
    language_badge: &mut String,
) -> Option<String> {
    let mut parody = None;
    for paren in trailing_parens.iter().filter(|s| !s.is_empty()) {
        if classify_flag_tag(paren, tags, language_badge) {
            continue;
        }
        if parody.is_none() {
            parody = Some(paren.clone());
            tags.push(TagInput::new(TagNamespace::Parody, paren));
        }
    }
    for bracket in trailing_brackets.iter().filter(|s| !s.is_empty()) {
        classify_flag_tag(bracket, tags, language_badge);
    }
    parody
}

fn append_header_tags(scan: &LeadingHeaderScan, tags: &mut Vec<TagInput>) {
    if let Some(ref g) = scan.group {
        tags.push(TagInput::new(TagNamespace::Group, g));
    }
    for a in &scan.artists {
        tags.push(TagInput::new(TagNamespace::Artist, a));
    }
    if let Some(ref ev) = scan.event {
        tags.push(TagInput::new(TagNamespace::Other, ev));
    }
}

fn apply_opf_language(lang: &str, parsed: &mut ParsedFilenameMeta) {
    let low = lang.trim().to_ascii_lowercase();
    if low.starts_with("zh") {
        parsed.language_badge = "中".to_string();
        parsed
            .tags
            .push(TagInput::new(TagNamespace::Language, "chinese"));
    } else if low.starts_with("ja") || low.starts_with("jp") {
        if parsed.language_badge.is_empty() {
            parsed.language_badge = "日".to_string();
        }
        parsed
            .tags
            .push(TagInput::new(TagNamespace::Language, "japanese"));
    } else if low.starts_with("en") {
        if parsed.language_badge.is_empty() {
            parsed.language_badge = "英".to_string();
        }
        parsed
            .tags
            .push(TagInput::new(TagNamespace::Language, "english"));
    }
}
