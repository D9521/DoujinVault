//! Bracket tokenization, trailing metadata peeling, and character utilities.

use super::classifiers::is_noise_or_flag_bracket;
use crate::model::TagInput;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum BracketKind {
    Round,
    Square,
}

#[derive(Debug)]
pub(super) enum RemainderSeg<'a> {
    Text(&'a str),
    Paren { raw: &'a str, inner: String },
    Bracket { raw: &'a str, inner: String },
}

pub(super) fn is_round_open(c: char) -> bool {
    matches!(c, '(' | '（')
}

pub(super) fn is_round_close(c: char) -> bool {
    matches!(c, ')' | '）')
}

pub(super) fn is_square_open(c: char) -> bool {
    matches!(c, '[' | '［' | '【')
}

pub(super) fn is_square_close(c: char) -> bool {
    matches!(c, ']' | '］' | '】')
}

pub(super) fn tokenize_remainder(remainder: &str) -> Vec<RemainderSeg<'_>> {
    let mut segs = Vec::new();
    let mut idx = 0usize;
    let mut text_start = 0usize;

    while idx < remainder.len() {
        let Some(ch) = remainder[idx..].chars().next() else {
            break;
        };
        let kind = if is_square_open(ch) {
            Some(BracketKind::Square)
        } else if is_round_open(ch) {
            Some(BracketKind::Round)
        } else {
            None
        };

        if let Some(k) = kind
            && let Some((inner, next_idx)) = read_balanced_family(remainder, idx, k)
        {
            if idx > text_start {
                segs.push(RemainderSeg::Text(&remainder[text_start..idx]));
            }
            let raw = &remainder[idx..next_idx];
            let seg = match k {
                BracketKind::Round => RemainderSeg::Paren {
                    raw,
                    inner: inner.trim().to_string(),
                },
                BracketKind::Square => RemainderSeg::Bracket {
                    raw,
                    inner: inner.trim().to_string(),
                },
            };
            segs.push(seg);
            idx = next_idx;
            text_start = idx;
            continue;
        }
        idx += ch.len_utf8();
    }

    if text_start < remainder.len() {
        segs.push(RemainderSeg::Text(&remainder[text_start..]));
    }
    segs
}

/// Peel trailing `(Parody)` / `[Flags]` / `【漢化組】` segments from the right end
/// while preserving at least one non-whitespace title segment before them.
/// Also strips trailing release-version tags (`v2`, `ver.2`) and truncated unclosed
/// brackets (`(紅`, `[无毒`) that otherwise block peeling preceding metadata tags.
pub(super) fn peel_trailing_metadata<'a>(
    segs: &mut Vec<RemainderSeg<'a>>,
) -> Vec<RemainderSeg<'a>> {
    let mut peeled = Vec::new();
    let has_non_ws_text = |items: &[RemainderSeg<'_>]| {
        items
            .iter()
            .any(|s| matches!(s, RemainderSeg::Text(t) if !t.trim().is_empty()))
    };

    while let Some(last) = segs.last() {
        match last {
            RemainderSeg::Text(t) if t.trim().is_empty() => {
                segs.pop();
            }
            RemainderSeg::Text(t)
                if has_non_ws_text(&segs[..segs.len() - 1])
                    && is_trailing_noise_or_truncated_text(t) =>
            {
                segs.pop();
            }
            RemainderSeg::Text(t) if strip_trailing_noise_suffix(t).is_some() => {
                if let Some(trimmed) = strip_trailing_noise_suffix(t)
                    && let Some(RemainderSeg::Text(slot)) = segs.last_mut()
                {
                    *slot = trimmed;
                }
            }
            RemainderSeg::Paren { inner, .. } | RemainderSeg::Bracket { inner, .. } => {
                let keep_peeling =
                    is_noise_or_flag_bracket(inner) || has_non_ws_text(&segs[..segs.len() - 1]);
                if !keep_peeling {
                    break;
                }
                if let Some(popped) = segs.pop() {
                    peeled.push(popped);
                }
            }
            RemainderSeg::Text(_) => break,
        }
    }
    peeled.reverse();
    peeled
}

fn is_trailing_noise_or_truncated_text(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() {
        return true;
    }
    // Truncated unclosed bracket caused by Windows MAX_PATH filename cutoff (e.g. `(紅`, `[无毒`)
    if let Some(first) = trimmed.chars().next()
        && (is_round_open(first) || is_square_open(first))
    {
        return true;
    }
    is_version_or_edition_word(trimmed)
}

fn strip_trailing_noise_suffix(raw: &str) -> Option<&str> {
    let trimmed = raw.trim_end();
    // Strip unclosed truncated bracket tail inside a text segment (e.g. `Title (紅`)
    for (idx, ch) in trimmed.char_indices().rev() {
        if is_round_open(ch) || is_square_open(ch) {
            let head = trimmed[..idx].trim_end();
            if head.chars().count() >= 3 {
                return Some(head);
            }
            break;
        }
        if is_round_close(ch) || is_square_close(ch) {
            break;
        }
    }
    // Strip trailing standalone version token separated by whitespace (e.g. `彼女催眠 1 v2`)
    if let Some((head, tail)) = trimmed.rsplit_once(char::is_whitespace) {
        let head_clean = head.trim_end();
        if !head_clean.is_empty() && is_version_or_edition_word(tail.trim()) {
            return Some(head_clean);
        }
    }
    None
}

fn is_version_or_edition_word(word: &str) -> bool {
    let low = word.to_ascii_lowercase();
    if matches!(
        low.as_str(),
        "fix" | "fixed" | "final" | "repack" | "dl" | "raw" | "修正版" | "重嵌版" | "整合"
    ) {
        return true;
    }
    let rest = low
        .strip_prefix("ver.")
        .or_else(|| low.strip_prefix("ver"))
        .or_else(|| low.strip_prefix("rev."))
        .or_else(|| low.strip_prefix("rev"))
        .or_else(|| low.strip_prefix('v'));
    let Some(num) = rest else {
        return false;
    };
    !num.is_empty()
        && num.len() <= 6
        && num.chars().next().is_some_and(|c| c.is_ascii_digit())
        && num.chars().all(|c| c.is_ascii_digit() || c == '.')
}

pub(super) fn assemble_body_title(
    segs: &[RemainderSeg<'_>],
    mut stripped_parens: Option<&mut Vec<String>>,
    mut stripped_brackets: Option<&mut Vec<String>>,
) -> String {
    let mut buf = String::new();
    for seg in segs {
        push_body_segment(seg, &mut buf, &mut stripped_parens, &mut stripped_brackets);
    }
    collapse_whitespace(&buf)
}

fn push_body_segment(
    seg: &RemainderSeg<'_>,
    buf: &mut String,
    stripped_parens: &mut Option<&mut Vec<String>>,
    stripped_brackets: &mut Option<&mut Vec<String>>,
) {
    match seg {
        RemainderSeg::Text(t) => buf.push_str(t),
        RemainderSeg::Bracket { raw, inner } if is_noise_or_flag_bracket(inner) => {
            if let Some(out) = stripped_brackets.as_deref_mut() {
                out.push(inner.clone());
            }
        }
        RemainderSeg::Paren { raw, inner } if is_noise_or_flag_bracket(inner) => {
            if let Some(out) = stripped_parens.as_deref_mut() {
                out.push(inner.clone());
            }
        }
        RemainderSeg::Bracket { raw, .. } | RemainderSeg::Paren { raw, .. } => buf.push_str(raw),
    }
}

fn collapse_whitespace(raw: &str) -> String {
    let mut cleaned = String::with_capacity(raw.len());
    let mut prev_ws = false;
    for ch in raw.trim().chars() {
        if ch.is_whitespace() {
            if !prev_ws {
                cleaned.push(' ');
                prev_ws = true;
            }
        } else {
            cleaned.push(ch);
            prev_ws = false;
        }
    }
    cleaned
}

pub(super) fn parse_circle_and_artists(raw: &str) -> (Option<String>, Vec<String>) {
    if let Some((open_idx, _)) = raw.char_indices().find(|&(_, c)| is_round_open(c))
        && let Some((inner, _)) = read_balanced_family(raw, open_idx, BracketKind::Round)
    {
        let circle = raw[..open_idx].trim();
        let artists = split_artists(&inner);
        let group = (!circle.is_empty()).then(|| circle.to_string());
        return (group, artists);
    }
    (None, split_artists(raw))
}

pub fn split_artists(raw: &str) -> Vec<String> {
    let mut out = Vec::new();
    for piece in raw.split([',', '、', '，', '&', '＆', '/', '／', '×']) {
        for sub in split_whitespace_x(piece) {
            let trimmed = sub.trim();
            if !trimmed.is_empty() {
                out.push(trimmed.to_string());
            }
        }
    }
    out
}

/// Split co-author pairs joined by whitespace-surrounded `x` / `X` (e.g. `alpha x beta`)
/// without breaking single names that contain the letter `x` (e.g. `x-ration`, `rex`).
fn split_whitespace_x(piece: &str) -> Vec<String> {
    let tokens: Vec<&str> = piece.split_whitespace().collect();
    if tokens.len() < 3 {
        return vec![piece.to_string()];
    }
    let mut groups: Vec<String> = Vec::new();
    let mut current: Vec<&str> = Vec::new();
    for tok in tokens {
        if tok.eq_ignore_ascii_case("x") && !current.is_empty() {
            groups.push(current.join(" "));
            current.clear();
        } else {
            current.push(tok);
        }
    }
    if !current.is_empty() {
        groups.push(current.join(" "));
    }
    groups
}

pub(super) fn strip_known_extension(name: &str) -> &str {
    let bytes = name.as_bytes();
    for ext in [".cbz", ".zip", ".cbr", ".rar", ".epub", ".pdf"] {
        if bytes.len() > ext.len()
            && bytes[bytes.len() - ext.len()..].eq_ignore_ascii_case(ext.as_bytes())
        {
            return &name[..bytes.len() - ext.len()];
        }
    }
    name
}

pub(super) fn read_balanced_family(
    s: &str,
    start: usize,
    kind: BracketKind,
) -> Option<(String, usize)> {
    let mut depth = 0usize;
    let mut inner_start = None;
    for (offset, ch) in s[start..].char_indices() {
        let is_open = match kind {
            BracketKind::Round => is_round_open(ch),
            BracketKind::Square => is_square_open(ch),
        };
        let is_close = match kind {
            BracketKind::Round => is_round_close(ch),
            BracketKind::Square => is_square_close(ch),
        };
        if is_open {
            depth += 1;
            if depth == 1 {
                inner_start = Some(start + offset + ch.len_utf8());
            }
        } else if is_close {
            depth = depth.saturating_sub(1);
            if depth == 0 {
                let is = inner_start?;
                let content = s[is..start + offset].to_string();
                let next_pos = start + offset + ch.len_utf8();
                return Some((content, next_pos));
            }
        }
    }
    None
}

pub(super) fn skip_ws(s: &str, mut pos: usize) -> usize {
    while pos < s.len() {
        let ch = s[pos..].chars().next().unwrap_or('\0');
        if ch.is_whitespace() {
            pos += ch.len_utf8();
        } else {
            break;
        }
    }
    pos
}

pub(super) fn dedup_tags(tags: &mut Vec<TagInput>) {
    let mut seen = std::collections::HashSet::new();
    tags.retain(|t| seen.insert((t.namespace, t.name.clone())));
}

pub(crate) fn to_halfwidth_ascii(c: char) -> char {
    match c {
        '\u{FF01}'..='\u{FF5E}' => char::from_u32((c as u32) - 0xFEE0).unwrap_or(c),
        '\u{3000}' => ' ',
        other => other,
    }
}

pub(crate) fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
    )
}
