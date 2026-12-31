//! E-Hentai `thumb` cover SHA-1 extraction, Python `repr(list)` tag parser,
//! and split-column / legacy-single-column tag extractors.

use super::schema::{DumpSchema, DumpSchemaKind, SPLIT_TAG_COLUMNS, row_str};
use crate::metadata::language_tag_to_badge;
use crate::model::{TagInput, TagNamespace};
use rusqlite::Row;
use std::collections::HashSet;

/// Safely extract the 40-character lowercase hexadecimal cover SHA-1 hash from an E-Hentai
/// thumbnail URL such as:
/// `https://ehgt.org/32/7b/327b3c0e6f33b586ef81a821d9fd0607bd464620-255758-1050-1500-jpg_l.jpg`
pub fn extract_eh_thumb_sha1(thumb: &str) -> Option<&str> {
    let trimmed = thumb.trim();
    if trimmed.is_empty() {
        return None;
    }
    let without_query = trimmed.split(['?', '#']).next().unwrap_or(trimmed);
    let last_segment = without_query.rsplit('/').next()?;
    let hash = last_segment.split(['-', '_', '.']).next()?;
    if hash.len() != 40 {
        return None;
    }
    hash.bytes()
        .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
        .then_some(hash)
}

/// Parse a Python `repr(list)` string (e.g. `"['catgirl', 'sole female']"` or
/// `r#"["don't", 'a\'b']"#`) into unescaped strings without panicking on malformed input.
pub fn parse_python_tag_list(raw: &str) -> Vec<String> {
    let trimmed = raw.trim();
    if trimmed.is_empty() || trimmed == "[]" || trimmed.eq_ignore_ascii_case("none") {
        return Vec::new();
    }

    let mut out = Vec::new();
    let mut chars = trimmed.chars().peekable();
    while let Some(ch) = chars.next() {
        if ch != '\'' && ch != '"' {
            continue;
        }
        let item = read_python_quoted_str(&mut chars, ch);
        let clean = item.trim();
        if !clean.is_empty() {
            out.push(clean.to_string());
        }
    }
    out
}

fn read_python_quoted_str(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    quote: char,
) -> String {
    let mut buf = String::new();
    while let Some(ch) = chars.next() {
        if ch == quote {
            break;
        }
        if ch != '\\' {
            buf.push(ch);
            continue;
        }
        let Some(esc) = chars.next() else {
            break;
        };
        match esc {
            '\\' => buf.push('\\'),
            '\'' => buf.push('\''),
            '"' => buf.push('"'),
            'n' => buf.push('\n'),
            'r' => buf.push('\r'),
            't' => buf.push('\t'),
            'x' => push_hex_escape(chars, 2, &mut buf),
            'u' => push_hex_escape(chars, 4, &mut buf),
            other => {
                buf.push('\\');
                buf.push(other);
            }
        }
    }
    buf
}

fn push_hex_escape(
    chars: &mut std::iter::Peekable<std::str::Chars<'_>>,
    digits: usize,
    buf: &mut String,
) {
    let mut hex = String::with_capacity(digits);
    for _ in 0..digits {
        let Some(&next) = chars.peek() else {
            break;
        };
        if !next.is_ascii_hexdigit() {
            break;
        }
        if let Some(d) = chars.next() {
            hex.push(d);
        }
    }
    if hex.len() == digits
        && let Ok(code) = u32::from_str_radix(&hex, 16)
        && let Some(decoded) = char::from_u32(code)
    {
        buf.push(decoded);
    }
}

/// Parse legacy single-column `tags` (JSON list, Python `repr(list)`, or comma-separated `ns:name`).
pub fn parse_dump_tags_legacy(raw: &str, category: &str) -> Vec<TagInput> {
    let trimmed = raw.trim();
    let raw_list: Vec<String> = if trimmed.starts_with('[') {
        serde_json::from_str::<Vec<String>>(trimmed)
            .unwrap_or_else(|_| parse_python_tag_list(trimmed))
    } else if !trimmed.is_empty() {
        trimmed
            .split(',')
            .map(|s| s.trim().trim_matches(['"', '\'']).to_string())
            .filter(|s| !s.is_empty())
            .collect()
    } else {
        Vec::new()
    };

    let mut tags = Vec::with_capacity(raw_list.len() + 1);
    for item in raw_list {
        if let Some((ns_str, name)) = item.split_once(':') {
            let ns = TagNamespace::from_str_loose(ns_str).unwrap_or(TagNamespace::Other);
            tags.push(TagInput::new(ns, name));
        } else {
            tags.push(TagInput::new(TagNamespace::Other, item));
        }
    }
    if !category.trim().is_empty() {
        tags.push(TagInput::new(TagNamespace::Category, category));
    }
    dedup_tag_inputs(&mut tags);
    tags
}

/// Parse all tags from a full SQLite row returned by `DumpSchema::build_select_sql`.
pub(crate) fn parse_row_tags(row: &Row<'_>, schema: &DumpSchema) -> Vec<TagInput> {
    let category = row_str(row, 4);
    match schema.kind {
        DumpSchemaKind::LegacySingleTags => parse_dump_tags_legacy(row_str(row, 9), category),
        DumpSchemaKind::SplitColumns => {
            let mut tags = Vec::new();
            for (idx, (_, ns)) in SPLIT_TAG_COLUMNS.iter().enumerate() {
                let raw = row_str(row, 9 + idx);
                if raw.is_empty() {
                    continue;
                }
                for name in parse_python_tag_list(raw) {
                    tags.push(TagInput::new(*ns, name));
                }
            }
            if !category.trim().is_empty() {
                tags.push(TagInput::new(TagNamespace::Category, category));
            }
            dedup_tag_inputs(&mut tags);
            tags
        }
    }
}

/// Extract artist and group tag names from a lightweight scan row (`build_scan_select_sql`).
pub(crate) fn extract_scan_row_artists(row: &Row<'_>, schema: &DumpSchema) -> Vec<String> {
    match schema.kind {
        DumpSchemaKind::SplitColumns => {
            let mut out = parse_python_tag_list(row_str(row, 7));
            out.extend(parse_python_tag_list(row_str(row, 8)));
            out
        }
        DumpSchemaKind::LegacySingleTags => parse_dump_tags_legacy(row_str(row, 7), "")
            .into_iter()
            .filter(|t| matches!(t.namespace, TagNamespace::Artist | TagNamespace::Group))
            .map(|t| t.name)
            .collect(),
    }
}

/// Extract language badge from a lightweight scan row (`build_scan_select_sql`).
pub(crate) fn extract_scan_row_lang_badge(row: &Row<'_>, schema: &DumpSchema) -> String {
    match schema.kind {
        DumpSchemaKind::SplitColumns => {
            for item in parse_python_tag_list(row_str(row, 9)) {
                if let Some(badge) = language_tag_to_badge(&item) {
                    return badge.to_string();
                }
            }
            String::new()
        }
        DumpSchemaKind::LegacySingleTags => {
            let tags = parse_dump_tags_legacy(row_str(row, 7), "");
            detect_lang_badge(&tags).unwrap_or_default()
        }
    }
}

/// Extract artist and group tag names from a full `build_select_sql` row.
pub(crate) fn extract_row_artists(row: &Row<'_>, schema: &DumpSchema) -> Vec<String> {
    match schema.kind {
        DumpSchemaKind::SplitColumns => {
            let mut out = parse_python_tag_list(row_str(row, 9));
            out.extend(parse_python_tag_list(row_str(row, 10)));
            out
        }
        DumpSchemaKind::LegacySingleTags => parse_dump_tags_legacy(row_str(row, 9), "")
            .into_iter()
            .filter(|t| matches!(t.namespace, TagNamespace::Artist | TagNamespace::Group))
            .map(|t| t.name)
            .collect(),
    }
}

/// Extract language badge from a full `build_select_sql` row.
pub(crate) fn extract_row_lang_badge(row: &Row<'_>, schema: &DumpSchema) -> String {
    match schema.kind {
        DumpSchemaKind::SplitColumns => {
            for item in parse_python_tag_list(row_str(row, 9 + 6)) {
                if let Some(badge) = language_tag_to_badge(&item) {
                    return badge.to_string();
                }
            }
            String::new()
        }
        DumpSchemaKind::LegacySingleTags => {
            let tags = parse_dump_tags_legacy(row_str(row, 9), "");
            detect_lang_badge(&tags).unwrap_or_default()
        }
    }
}

pub(crate) fn detect_lang_badge(tags: &[TagInput]) -> Option<String> {
    tags.iter()
        .filter(|t| t.namespace == TagNamespace::Language)
        .find_map(|t| language_tag_to_badge(&t.name).map(str::to_string))
}

fn dedup_tag_inputs(tags: &mut Vec<TagInput>) {
    let mut seen: HashSet<(TagNamespace, String)> = HashSet::with_capacity(tags.len());
    tags.retain(|t| !t.name.is_empty() && seen.insert((t.namespace, t.name.clone())));
}
