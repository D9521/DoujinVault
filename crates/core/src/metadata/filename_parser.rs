//! Tier 0 zero-latency doujinshi filename parser & EPUB OPF metadata fusion.
//!
//! Recognizes mainstream naming conventions such as:
//! `(C103) [Circle (Artist)] Title (Parody) [Chinese] [Uncensored] [DL版]`

use crate::archive::EmbeddedMeta;
use crate::model::{TagInput, TagNamespace};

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
    let mut pos = 0usize;
    let mut seen_event = false;
    let mut seen_author = false;

    while pos < stem.len() {
        pos = skip_ws(stem, pos);
        let Some(ch) = stem[pos..].chars().next() else {
            break;
        };
        if is_round_open(ch) {
            if let Some((inner, next_pos)) = read_balanced_family(stem, pos, BracketKind::Round) {
                let after = skip_ws(stem, next_pos);
                let next_is_square = stem[after..].chars().next().is_some_and(is_square_open);
                if is_noise_or_flag_bracket(inner.trim()) {
                    pos = after;
                    continue;
                }
                if !seen_event && (next_is_square || looks_like_event(inner.trim())) {
                    seen_event = true;
                    pos = after;
                    continue;
                }
            }
            break;
        }
        if is_square_open(ch) {
            if let Some((inner, next_pos)) = read_balanced_family(stem, pos, BracketKind::Square) {
                let trimmed = inner.trim();
                let after = skip_ws(stem, next_pos);
                if is_noise_or_flag_bracket(trimmed) {
                    pos = after;
                    continue;
                }
                if !seen_author && after < stem.len() {
                    seen_author = true;
                    pos = after;
                    continue;
                }
            }
            break;
        }
        break;
    }

    let remainder = &stem[pos..];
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

    let mut pos = 0usize;
    let mut event: Option<String> = None;
    let mut group: Option<String> = None;
    let mut artists: Vec<String> = Vec::new();
    let mut parody: Option<String> = None;
    let mut tags: Vec<TagInput> = Vec::new();
    let mut language_badge = String::new();

    // 1. Leading header tokens in flexible order:
    //    optional leading `[Scanlation/Flag]`, `(Event)`, `[Circle (Artist)]`
    while pos < stem.len() {
        pos = skip_ws(stem, pos);
        let Some(ch) = stem[pos..].chars().next() else {
            break;
        };
        if is_round_open(ch) {
            if let Some((inner, next_pos)) = read_balanced_family(stem, pos, BracketKind::Round) {
                let trimmed = inner.trim();
                let after = skip_ws(stem, next_pos);
                let next_is_square = stem[after..].chars().next().is_some_and(is_square_open);
                if is_noise_or_flag_bracket(trimmed) {
                    classify_flag_tag(trimmed, &mut tags, &mut language_badge);
                    pos = after;
                    continue;
                }
                if event.is_none() && (next_is_square || looks_like_event(trimmed)) {
                    if !trimmed.is_empty() {
                        event = Some(trimmed.to_string());
                    }
                    pos = after;
                    continue;
                }
            }
            break;
        }
        if is_square_open(ch) {
            if let Some((inner, next_pos)) = read_balanced_family(stem, pos, BracketKind::Square) {
                let trimmed = inner.trim();
                let after = skip_ws(stem, next_pos);
                if is_noise_or_flag_bracket(trimmed) {
                    classify_flag_tag(trimmed, &mut tags, &mut language_badge);
                    pos = after;
                    continue;
                }
                if group.is_none() && artists.is_empty() && after < stem.len() {
                    let (g, a) = parse_circle_and_artists(trimmed);
                    group = g;
                    artists = a;
                    pos = after;
                    continue;
                }
            }
            break;
        }
        break;
    }

    // 2. Remaining text contains Title (possibly with meaningful inner `【...】`)
    //    followed by trailing `(Parody)` + `[Language]` / `[Flags]` / `【漢化組】`.
    let remainder = &stem[pos..];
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

    // Extract parody from trailing `(...)` if not a generic edition note
    for paren in trailing_parens {
        if paren.is_empty() {
            continue;
        }
        if classify_flag_tag(&paren, &mut tags, &mut language_badge) {
            continue;
        }
        if parody.is_none() {
            parody = Some(paren.clone());
            tags.push(TagInput::new(TagNamespace::Parody, paren));
        }
    }

    // Extract language & flags from trailing `[...]`
    for bracket in trailing_brackets {
        if bracket.is_empty() {
            continue;
        }
        classify_flag_tag(&bracket, &mut tags, &mut language_badge);
    }

    if let Some(ref g) = group {
        tags.push(TagInput::new(TagNamespace::Group, g));
    }
    for a in &artists {
        tags.push(TagInput::new(TagNamespace::Artist, a));
    }
    if let Some(ref ev) = event {
        tags.push(TagInput::new(TagNamespace::Other, ev));
    }

    dedup_tags(&mut tags);
    let title_norm = normalize_title(&title);

    ParsedFilenameMeta {
        title,
        title_jp: String::new(),
        title_norm,
        event,
        group,
        artists,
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

    if let Some(ref opf_title) = meta.title {
        let trimmed = opf_title.trim();
        if !trimmed.is_empty() {
            parsed.title = trimmed.to_string();
            parsed.title_norm = normalize_title(trimmed);
        }
    }

    for creator in &meta.creators {
        let trimmed = creator.trim();
        if !trimmed.is_empty() {
            if !parsed.artists.iter().any(|a| a.eq_ignore_ascii_case(trimmed)) {
                parsed.artists.push(trimmed.to_string());
            }
            parsed.tags.push(TagInput::new(TagNamespace::Artist, trimmed));
        }
    }

    if let Some(ref lang) = meta.language {
        let low = lang.trim().to_ascii_lowercase();
        if low.starts_with("zh") {
            parsed.language_badge = "中".to_string();
            parsed.tags.push(TagInput::new(TagNamespace::Language, "chinese"));
        } else if low.starts_with("ja") || low.starts_with("jp") {
            if parsed.language_badge.is_empty() {
                parsed.language_badge = "日".to_string();
            }
            parsed.tags.push(TagInput::new(TagNamespace::Language, "japanese"));
        } else if low.starts_with("en") {
            if parsed.language_badge.is_empty() {
                parsed.language_badge = "英".to_string();
            }
            parsed.tags.push(TagInput::new(TagNamespace::Language, "english"));
        }
    }

    for subj in &meta.subjects {
        let trimmed = subj.trim();
        if !trimmed.is_empty() {
            parsed.tags.push(TagInput::new(TagNamespace::Other, trimmed));
        }
    }

    dedup_tags(&mut parsed.tags);
    parsed
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
enum BracketKind {
    Round,
    Square,
}

#[derive(Debug)]
enum RemainderSeg<'a> {
    Text(&'a str),
    Paren { raw: &'a str, inner: String },
    Bracket { raw: &'a str, inner: String },
}

fn is_round_open(c: char) -> bool {
    matches!(c, '(' | '（')
}

fn is_round_close(c: char) -> bool {
    matches!(c, ')' | '）')
}

fn is_square_open(c: char) -> bool {
    matches!(c, '[' | '［' | '【')
}

fn is_square_close(c: char) -> bool {
    matches!(c, ']' | '］' | '】')
}

fn tokenize_remainder(remainder: &str) -> Vec<RemainderSeg<'_>> {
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
            match k {
                BracketKind::Round => segs.push(RemainderSeg::Paren {
                    raw,
                    inner: inner.trim().to_string(),
                }),
                BracketKind::Square => segs.push(RemainderSeg::Bracket {
                    raw,
                    inner: inner.trim().to_string(),
                }),
            }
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
fn peel_trailing_metadata<'a>(segs: &mut Vec<RemainderSeg<'a>>) -> Vec<RemainderSeg<'a>> {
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
            RemainderSeg::Paren { inner, .. } | RemainderSeg::Bracket { inner, .. } => {
                let is_flag = is_noise_or_flag_bracket(inner);
                // Peel if there is title text earlier, or if this bracket is a known noise flag.
                let keep_peeling = is_flag || has_non_ws_text(&segs[..segs.len() - 1]);
                if keep_peeling {
                    if let Some(popped) = segs.pop() {
                        peeled.push(popped);
                    }
                } else {
                    break;
                }
            }
            RemainderSeg::Text(_) => break,
        }
    }
    peeled.reverse();
    peeled
}

fn assemble_body_title(
    segs: &[RemainderSeg<'_>],
    mut stripped_parens: Option<&mut Vec<String>>,
    mut stripped_brackets: Option<&mut Vec<String>>,
) -> String {
    let mut buf = String::new();
    for seg in segs {
        match seg {
            RemainderSeg::Text(t) => buf.push_str(t),
            RemainderSeg::Bracket { raw, inner } => {
                if is_noise_or_flag_bracket(inner) {
                    if let Some(out) = stripped_brackets.as_deref_mut() {
                        out.push(inner.clone());
                    }
                } else {
                    buf.push_str(raw);
                }
            }
            RemainderSeg::Paren { raw, inner } => {
                if is_noise_or_flag_bracket(inner) {
                    if let Some(out) = stripped_parens.as_deref_mut() {
                        out.push(inner.clone());
                    }
                } else {
                    buf.push_str(raw);
                }
            }
        }
    }
    // Collapse redundant whitespace without injecting spaces inside CJK tokens.
    let mut cleaned = String::with_capacity(buf.len());
    let mut prev_ws = false;
    for ch in buf.trim().chars() {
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

fn parse_circle_and_artists(raw: &str) -> (Option<String>, Vec<String>) {
    if let Some((open_idx, _)) = raw.char_indices().find(|&(_, c)| is_round_open(c))
        && let Some((inner, _)) = read_balanced_family(raw, open_idx, BracketKind::Round)
    {
        let circle = raw[..open_idx].trim();
        let artists = split_artists(&inner);
        let group = (!circle.is_empty()).then(|| circle.to_string());
        return (group, artists);
    }
    // Single bracket without parens: treat as artist(s)
    (None, split_artists(raw))
}

fn split_artists(raw: &str) -> Vec<String> {
    raw.split([',', '、', '，', '&', '＆'])
        .map(str::trim)
        .filter(|s| !s.is_empty())
        .map(ToString::to_string)
        .collect()
}

fn classify_flag_tag(raw: &str, tags: &mut Vec<TagInput>, lang_badge: &mut String) -> bool {
    let low = raw.to_ascii_lowercase();
    let mut matched = false;

    if low.contains("chinese")
        || raw.contains("漢化")
        || raw.contains("汉化")
        || raw.contains("中文")
        || raw.contains("中國")
        || raw.contains("中国")
        || raw.contains("翻譯")
        || raw.contains("翻译")
        || raw.contains("嵌字")
        || raw.contains("重嵌")
        || raw.contains("機翻")
        || raw.contains("机翻")
        || raw.contains("簡體")
        || raw.contains("简体")
        || raw.contains("繁體")
        || raw.contains("繁体")
    {
        *lang_badge = "中".to_string();
        tags.push(TagInput::new(TagNamespace::Language, "chinese"));
        tags.push(TagInput::new(TagNamespace::Language, "translated"));
        matched = true;
    } else if low == "english"
        || (low.contains("eng") && low.contains("trans"))
        || raw.contains("英訳")
        || raw.contains("英譯")
    {
        if lang_badge.is_empty() {
            *lang_badge = "英".to_string();
        }
        tags.push(TagInput::new(TagNamespace::Language, "english"));
        matched = true;
    } else if low == "japanese" || raw == "日文" || raw == "生肉" {
        if lang_badge.is_empty() {
            *lang_badge = "日".to_string();
        }
        tags.push(TagInput::new(TagNamespace::Language, "japanese"));
        matched = true;
    } else if low == "korean" || raw.contains("韓") || raw.contains("韩") {
        if lang_badge.is_empty() {
            *lang_badge = "韓".to_string();
        }
        tags.push(TagInput::new(TagNamespace::Language, "korean"));
        matched = true;
    }

    if low.contains("uncensored")
        || low.contains("decensored")
        || raw.contains("無修正")
        || raw.contains("无修正")
        || raw.contains("無修")
        || raw.contains("无修")
        || raw.contains("去碼")
        || raw.contains("去码")
        || raw.contains("無碼")
        || raw.contains("无码")
        || raw.contains("疏碼")
        || raw.contains("疏码")
    {
        tags.push(TagInput::new(TagNamespace::Other, "uncensored"));
        matched = true;
    }

    if low == "digital" || low == "dl" || low == "dl版" || raw.contains("電子版") || raw.contains("电子版") {
        tags.push(TagInput::new(TagNamespace::Other, "digital"));
        matched = true;
    }

    if low.contains("full color") || raw.contains("全彩") || raw.contains("上色") {
        tags.push(TagInput::new(TagNamespace::Other, "full color"));
        matched = true;
    }

    if low == "ongoing"
        || low == "incomplete"
        || raw.contains("未完")
        || raw.contains("合集")
        || raw.contains("進行中")
        || raw.contains("进行中")
    {
        tags.push(TagInput::new(TagNamespace::Other, raw));
        matched = true;
    }

    matched
}

fn looks_like_date_bracket(s: &str) -> bool {
    let trimmed = s.trim();
    if trimmed.len() < 6 || trimmed.len() > 10 {
        return false;
    }
    if !trimmed
        .chars()
        .all(|c| c.is_ascii_digit() || c == '.' || c == '-' || c == '/')
    {
        return false;
    }
    let digits: String = trimmed.chars().filter(|c| c.is_ascii_digit()).collect();
    if !(digits.len() == 6 || digits.len() == 8) {
        return false;
    }
    digits.starts_with("19") || digits.starts_with("20")
}

/// Returns `true` when the text inside a bracket is a known scanlation / edition / language /
/// date / publication noise marker rather than part of the work's actual title or circle/artist name.
pub(crate) fn is_noise_or_flag_bracket(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || looks_like_date_bracket(trimmed) {
        return true;
    }
    let mut dummy_tags = Vec::new();
    let mut dummy_lang = String::new();
    if classify_flag_tag(trimmed, &mut dummy_tags, &mut dummy_lang) {
        return true;
    }
    let low = trimmed.to_ascii_lowercase();
    low == "translated"
        || low == "raw"
        || low == "scan"
        || low == "2d-market"
        || low.contains("scanlat")
        || low.contains("repack")
        || trimmed == "单行本"
        || trimmed == "単行本"
        || trimmed == "成年コミック"
        || trimmed == "同人CG集"
        || low == "同人cg集"
        || trimmed.contains("掃圖")
        || trimmed.contains("扫图")
        || trimmed.contains("修圖")
        || trimmed.contains("修图")
        || trimmed.contains("潤色")
        || trimmed.contains("润色")
        || trimmed.contains("出資")
        || trimmed.contains("出资")
        || trimmed.contains("個人")
        || trimmed.contains("个人")
        || trimmed.contains("匯總")
        || trimmed.contains("汇总")
        || trimmed.contains("無白碼")
        || trimmed.contains("无白码")
        || trimmed.contains("無白码")
}

fn looks_like_event(s: &str) -> bool {
    let low = s.to_ascii_lowercase();
    (low.starts_with('c') && low.len() >= 2 && low[1..].chars().all(|c| c.is_ascii_digit()))
        || low.contains("comic")
        || low.contains("comiket")
        || low.contains("spark")
        || (low.starts_with("ff") && low.len() >= 3 && low[2..].chars().all(|c| c.is_ascii_digit()))
        || s.contains("例大祭")
        || s.contains("サンクリ")
        || s.contains("紅楼夢")
        || s.contains("砲雷撃戦")
        || s.contains("エアコミケ")
        || s.contains("にじそうさく")
        || s.contains("コミティア")
        || s.contains("ふたけっと")
        || s.contains("とら祭り")
        || s.contains("コミック")
        || s == "同人誌"
}

fn strip_known_extension(name: &str) -> &str {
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

fn read_balanced_family(s: &str, start: usize, kind: BracketKind) -> Option<(String, usize)> {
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

fn skip_ws(s: &str, mut pos: usize) -> usize {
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

fn dedup_tags(tags: &mut Vec<TagInput>) {
    let mut seen = std::collections::HashSet::new();
    tags.retain(|t| seen.insert((t.namespace, t.name.clone())));
}

fn to_halfwidth_ascii(c: char) -> char {
    match c {
        '\u{FF01}'..='\u{FF5E}' => char::from_u32((c as u32) - 0xFEE0).unwrap_or(c),
        '\u{3000}' => ' ',
        other => other,
    }
}

fn is_cjk(c: char) -> bool {
    matches!(
        c as u32,
        0x3040..=0x30FF
            | 0x3400..=0x4DBF
            | 0x4E00..=0x9FFF
            | 0xAC00..=0xD7AF
            | 0xF900..=0xFAFF
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_16_real_world_doujinshi_filenames() {
        // 1. Standard Comiket + Circle + Artist + Parody + Chinese + Uncensored
        let p1 = parse_doujin_filename(
            "(C103) [BlueSky (Aoi Sora)] Summer Memories (Blue Archive) [Chinese] [Uncensored].cbz",
        );
        assert_eq!(p1.event.as_deref(), Some("C103"));
        assert_eq!(p1.group.as_deref(), Some("BlueSky"));
        assert_eq!(p1.artists, vec!["Aoi Sora"]);
        assert_eq!(p1.title, "Summer Memories");
        assert_eq!(p1.parody.as_deref(), Some("Blue Archive"));
        assert_eq!(p1.language_badge, "中");
        assert!(p1.tags.iter().any(|t| t.name == "uncensored"));

        // 2. Full-width brackets + Traditional Chinese translation + DL版
        let p2 = parse_doujin_filename(
            "（COMIC1☆22）【夜空社團 (星野光)】星光下的約定（蔚藍檔案）[個人漢化] [無修正] [DL版].cbz",
        );
        assert_eq!(p2.event.as_deref(), Some("COMIC1☆22"));
        assert_eq!(p2.group.as_deref(), Some("夜空社團"));
        assert_eq!(p2.artists, vec!["星野光"]);
        assert_eq!(p2.title, "星光下的約定");
        assert_eq!(p2.parody.as_deref(), Some("蔚藍檔案"));
        assert_eq!(p2.language_badge, "中");
        assert!(p2.tags.iter().any(|t| t.name == "digital"));

        // 3. Multiple artists separated by 、
        let p3 = parse_doujin_filename(
            "(C102) [DualWorks (Alpha、Beta)] Joint Anthology (Fate Grand Order) [中國翻譯].zip",
        );
        assert_eq!(p3.artists, vec!["Alpha", "Beta"]);
        assert_eq!(p3.parody.as_deref(), Some("Fate Grand Order"));

        // 4. Artist only (no circle) + English
        let p4 = parse_doujin_filename("[Mizuryu Kei] Pure Love Story [English].cbr");
        assert_eq!(p4.group, None);
        assert_eq!(p4.artists, vec!["Mizuryu Kei"]);
        assert_eq!(p4.title, "Pure Love Story");
        assert_eq!(p4.language_badge, "英");

        // 5. Reitaisai Touhou raw Japanese
        let p5 = parse_doujin_filename("(例大祭20) [幻想鄉茶屋 (博麗)] 紅魔館の午後 (東方Project) [生肉].rar");
        assert_eq!(p5.event.as_deref(), Some("例大祭20"));
        assert_eq!(p5.group.as_deref(), Some("幻想鄉茶屋"));
        assert_eq!(p5.artists, vec!["博麗"]);
        assert_eq!(p5.parody.as_deref(), Some("東方Project"));
        assert_eq!(p5.language_badge, "日");

        // 6. Full color + Decensored
        let p6 = parse_doujin_filename("[ColorLab (Niji)] Rainbow Days [Full Color] [Decensored].cbz");
        assert_eq!(p6.title, "Rainbow Days");
        assert!(p6.tags.iter().any(|t| t.name == "full color"));
        assert!(p6.tags.iter().any(|t| t.name == "uncensored"));

        // 7. Korean translation
        let p7 = parse_doujin_filename("(C101) [CircleK (Kim)] Midnight Café [Korean].cbz");
        assert_eq!(p7.language_badge, "韓");
        assert_eq!(p7.title, "Midnight Café");

        // 8. Title with no brackets at all
        let p8 = parse_doujin_filename("Original_Sketchbook_2025.pdf");
        assert_eq!(p8.title, "Original_Sketchbook_2025");
        assert!(p8.artists.is_empty());

        // 9. Sankuri event + Simplified Chinese scanlation group
        let p9 = parse_doujin_filename(
            "(サンクリ2023) [白雪亭 (雪乃)] 冬日戀曲 (原神) [空気系☆漢化] [去碼].cbz",
        );
        assert_eq!(p9.event.as_deref(), Some("サンクリ2023"));
        assert_eq!(p9.parody.as_deref(), Some("原神"));
        assert_eq!(p9.language_badge, "中");

        // 10. Multiple artists separated by &
        let p10 = parse_doujin_filename("[Studio X (Ken & Ryu)] Street Tales [Digital].epub");
        assert_eq!(p10.group.as_deref(), Some("Studio X"));
        assert_eq!(p10.artists, vec!["Ken", "Ryu"]);
        assert_eq!(p10.title, "Street Tales");

        // 11. Fancy Frontier event
        let p11 = parse_doujin_filename("(FF42) [台灣社團 (阿明)] 夜市冒險 [中文] [全彩].cbz");
        assert_eq!(p11.event.as_deref(), Some("FF42"));
        assert_eq!(p11.language_badge, "中");
        assert!(p11.tags.iter().any(|t| t.name == "full color"));

        // 12. Leading language flag only (should NOT be misparsed as artist)
        let p12 = parse_doujin_filename("[漢化] 獨立作品標題.cbz");
        assert!(p12.artists.is_empty());
        assert_eq!(p12.language_badge, "中");
        assert_eq!(p12.title, "獨立作品標題");

        // 13. Nested parentheses in title / parody
        let p13 = parse_doujin_filename("(C100) [CircleA (AuthorA)] Title Part 2 (Azurlane) [無碼].cbz");
        assert_eq!(p13.title, "Title Part 2");
        assert_eq!(p13.parody.as_deref(), Some("Azurlane"));
        assert!(p13.tags.iter().any(|t| t.name == "uncensored"));

        // 14. Kouroumu event
        let p14 = parse_doujin_filename("(紅楼夢18) [紅魔書房 (咲夜)] 紅茶指南 (東方Project).cbz");
        assert_eq!(p14.event.as_deref(), Some("紅楼夢18"));
        assert_eq!(p14.title, "紅茶指南");

        // 15. Title normalization consistency across bracketed variations
        let p15a = parse_doujin_filename("(C103) [Foo (Bar)] Hello, World!! (Parody) [Chinese].cbz");
        let p15b = parse_doujin_filename("[Bar] Ｈｅｌｌｏ　Ｗｏｒｌｄ! [English].zip");
        assert_eq!(p15a.title_norm, p15b.title_norm);
        assert_eq!(p15a.title_norm, "helloworld");

        // 16. EPUB OPF metadata fusion overrides raw filename cleanly
        let opf = EmbeddedMeta {
            title: Some("EPUB 正式書名".to_string()),
            creators: vec!["OPF 作者".to_string()],
            language: Some("zh-TW".to_string()),
            subjects: vec!["schoolgirl uniform".to_string()],
        };
        let p16 = fuse_with_embedded_meta(parse_doujin_filename("book_001.epub"), Some(&opf));
        assert_eq!(p16.title, "EPUB 正式書名");
        assert_eq!(p16.language_badge, "中");
        assert!(p16.artists.contains(&"OPF 作者".to_string()));
        assert!(p16.tags.iter().any(|t| t.name == "schoolgirl uniform"));
    }

    #[test]
    fn preserves_inner_lenticular_brackets_and_parses_leading_scanlation_tags() {
        // Real library case: in-title `【センシティブな】` must NOT be stripped
        let p_inner = parse_doujin_filename(
            "[30分5000円ポッキリ (鏡植草)] 推しの【センシティブな】本。 (にじさんじ) [DL版].cbz",
        );
        assert_eq!(p_inner.group.as_deref(), Some("30分5000円ポッキリ"));
        assert_eq!(p_inner.artists, vec!["鏡植草"]);
        assert_eq!(p_inner.title, "推しの【センシティブな】本。");
        assert_eq!(p_inner.parody.as_deref(), Some("にじさんじ"));
        assert!(p_inner.tags.iter().any(|t| t.name == "digital"));
        assert_eq!(
            normalize_title(&p_inner.title),
            normalize_title(
                "[30分5000円ポッキリ (鏡植草)] 推しの【センシティブな】本。 (にじさんじ) [DL版]"
            )
        );

        // Real library case: leading scanlation group before `(C96) [Circle (Artist)]`
        let p_lead1 = parse_doujin_filename(
            "[臭鼬娘漢化組] (C96) [Bonsketch (ぼんすけ)] くんくんくん [中国翻訳].cbz",
        );
        assert_eq!(p_lead1.event.as_deref(), Some("C96"));
        assert_eq!(p_lead1.group.as_deref(), Some("Bonsketch"));
        assert_eq!(p_lead1.artists, vec!["ぼんすけ"]);
        assert_eq!(p_lead1.title, "くんくんくん");
        assert_eq!(p_lead1.language_badge, "中");

        // Multiple leading flags before `[Circle (Artist)]`
        let p_lead2 = parse_doujin_filename(
            "[臭鼬娘漢化組] [Digital] [Bonsketch (ぼんすけ)] 現れた痴女は年下喰いのスカトロ変態でした 番外編.cbz",
        );
        assert_eq!(p_lead2.group.as_deref(), Some("Bonsketch"));
        assert_eq!(p_lead2.artists, vec!["ぼんすけ"]);
        assert_eq!(p_lead2.title, "現れた痴女は年下喰いのスカトロ変態でした 番外編");
        assert_eq!(p_lead2.language_badge, "中");
        assert!(p_lead2.tags.iter().any(|t| t.name == "digital"));

        // Trailing `【...】` scanlation group MUST still be stripped
        let p_trail = parse_doujin_filename(
            "(C95) [ANIMAL SERVICE (haison)] 三蔵ちゃんと馬(FateGrand Order) 【不咕鸟汉化组】.cbz",
        );
        assert_eq!(p_trail.event.as_deref(), Some("C95"));
        assert_eq!(p_trail.group.as_deref(), Some("ANIMAL SERVICE"));
        assert_eq!(p_trail.artists, vec!["haison"]);
        assert_eq!(p_trail.title, "三蔵ちゃんと馬");
        assert_eq!(p_trail.parody.as_deref(), Some("FateGrand Order"));
        assert_eq!(p_trail.language_badge, "中");

        // UTF-8 char boundary safety on short CJK strings without extension
        assert_eq!(normalize_title("星光下的約定"), "星光下的約定");
        assert_eq!(normalize_title("バカ豚"), "バカ豚");

        // Date bracket `[2019.02]` must NOT be misparsed as artist
        let p_date = parse_doujin_filename("[2019.02] 孕み神と憑かれた姪 [新桥月白日语社汉化].cbz");
        assert!(p_date.artists.is_empty());
        assert_eq!(p_date.title, "孕み神と憑かれた姪");

        // Publication / magazine headers after `[Artist]` must be stripped from title
        let p_tank = parse_doujin_filename("[むちゃ] (单行本) むちゃBOX [4K掃圖組].cbz");
        assert_eq!(p_tank.artists, vec!["むちゃ"]);
        assert_eq!(p_tank.title, "むちゃBOX");

        let p_mag = parse_doujin_filename(
            "[もんぷち] (COMIC失楽天 2017年05月号) 暇つぶしシましょ！ [MJK-17-Z576] [無邪気漢化組] [無修正].cbz",
        );
        assert_eq!(p_mag.artists, vec!["もんぷち"]);
        assert_eq!(p_mag.title, "暇つぶしシましょ！");
    }
}
