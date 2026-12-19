//! Pure logic helpers for the visual Book Metadata & Tag Editor:
//! - Smart tag parsing (single, batch comma/newline, `ns:name`, full-width `：`, Chinese reverse-lookup)
//! - Bilingual suggestion ranking (library DB + EhTagTranslation dict + built-in language/category presets)
//! - Clean batch text formatting (grouped by namespace) & language badge inference
//! - Filename auto-parse merge helper

use crate::metadata::filename_parser::parse_doujin_filename;
use crate::model::{Tag, TagInput, TagNamespace};
use std::collections::{HashMap, HashSet};

pub type TranslationDict = HashMap<(TagNamespace, String), String>;

const LANGUAGE_PRESETS: &[(&str, &str)] = &[
    ("chinese", "中文"),
    ("translated", "翻譯"),
    ("japanese", "日文"),
    ("english", "英文"),
    ("korean", "韓文"),
    ("rewrite", "改圖"),
];

const CATEGORY_PRESETS: &[(&str, &str)] = &[
    ("doujinshi", "同人誌"),
    ("manga", "漫畫"),
    ("artistcg", "畫師CG"),
    ("gamecg", "遊戲CG"),
    ("non-h", "全年齡"),
    ("western", "歐美"),
    ("misc", "雜項"),
];

/// Split a raw tag string (`artist:foo`, `女性：眼鏡`, or comma/semicolon/newline-separated batch)
/// into normalized, deduplicated `TagInput` items.
///
/// When `dict` is provided, both canonical English names (getting `name_zh` attached) and
/// exact Chinese labels (reverse-mapped to their canonical English name) are supported.
pub fn parse_tag_entries(
    raw: &str,
    default_ns: TagNamespace,
    dict: Option<&TranslationDict>,
) -> Vec<TagInput> {
    let mut out = Vec::new();
    let mut seen: HashSet<(TagNamespace, String)> = HashSet::new();

    for piece in raw.split([',', '，', ';', '；', '\n', '\r']) {
        let trimmed = piece.trim();
        if trimmed.is_empty() {
            continue;
        }

        let (ns, raw_name) = split_namespace_prefix(trimmed)
            .map(|(parsed_ns, rest)| (parsed_ns, rest.trim()))
            .unwrap_or((default_ns, trimmed));

        if raw_name.is_empty() {
            continue;
        }

        let resolved = resolve_tag_with_dict(ns, raw_name, dict);
        let key = (resolved.namespace, resolved.name.clone());
        if !key.1.is_empty() && seen.insert(key) {
            out.push(resolved);
        }
    }

    out
}

fn split_namespace_prefix(s: &str) -> Option<(TagNamespace, &str)> {
    let (prefix, rest) = s.split_once(':').or_else(|| s.split_once('：'))?;
    let ns = TagNamespace::from_str_loose(prefix)?;
    Some((ns, rest))
}

fn resolve_tag_with_dict(
    ns: TagNamespace,
    raw_name: &str,
    dict: Option<&TranslationDict>,
) -> TagInput {
    let normalized = raw_name.trim().to_ascii_lowercase();

    // 1. Direct canonical match in dict under chosen namespace
    if let Some(d) = dict {
        if let Some(zh) = d.get(&(ns, normalized.clone())) {
            return TagInput {
                namespace: ns,
                name: normalized,
                name_zh: Some(zh.clone()),
            };
        }

        // 2. Exact Chinese label reverse-lookup (prefer selected namespace first, then any namespace)
        let raw_trimmed = raw_name.trim();
        if !raw_trimmed.is_ascii() {
            if let Some(((_, en), zh)) = d
                .iter()
                .find(|((d_ns, _), zh)| *d_ns == ns && zh.eq_ignore_ascii_case(raw_trimmed))
            {
                return TagInput {
                    namespace: ns,
                    name: en.clone(),
                    name_zh: Some(zh.clone()),
                };
            }
            if let Some(((d_ns, en), zh)) = d
                .iter()
                .find(|((_, _), zh)| zh.eq_ignore_ascii_case(raw_trimmed))
            {
                return TagInput {
                    namespace: *d_ns,
                    name: en.clone(),
                    name_zh: Some(zh.clone()),
                };
            }
        }
    }

    // 3. Built-in Chinese preset reverse-lookup for Language / Category even without EhTagTranslation
    if ns == TagNamespace::Language {
        for &(en, zh) in LANGUAGE_PRESETS {
            if normalized == en || raw_name.trim() == zh {
                return TagInput {
                    namespace: ns,
                    name: en.to_string(),
                    name_zh: Some(zh.to_string()),
                };
            }
        }
    } else if ns == TagNamespace::Category {
        for &(en, zh) in CATEGORY_PRESETS {
            if normalized == en || raw_name.trim() == zh {
                return TagInput {
                    namespace: ns,
                    name: en.to_string(),
                    name_zh: Some(zh.to_string()),
                };
            }
        }
    }

    TagInput::new(ns, normalized)
}

/// Format tags cleanly grouped by namespace (one category per line) for Batch Text Mode.
pub fn format_tags_for_batch_text(tags: &[TagInput]) -> String {
    const ORDER: [TagNamespace; 10] = [
        TagNamespace::Artist,
        TagNamespace::Group,
        TagNamespace::Parody,
        TagNamespace::Character,
        TagNamespace::Female,
        TagNamespace::Male,
        TagNamespace::Mixed,
        TagNamespace::Language,
        TagNamespace::Category,
        TagNamespace::Other,
    ];

    let mut lines = Vec::new();
    for ns in ORDER {
        let items: Vec<String> = tags
            .iter()
            .filter(|t| t.namespace == ns && !t.name.trim().is_empty())
            .map(|t| format!("{}:{}", t.namespace.as_str(), t.name.trim()))
            .collect();
        if !items.is_empty() {
            lines.push(items.join(", "));
        }
    }
    lines.join("\n")
}

/// Infer the short cover-card language badge (`中`, `日`, `英`, `韓`, or empty) from `language:*` tags.
pub fn infer_language_badge_from_tags(tags: &[TagInput]) -> String {
    let mut has_translated = false;
    for t in tags {
        if t.namespace != TagNamespace::Language {
            continue;
        }
        match t.name.trim().to_ascii_lowercase().as_str() {
            "chinese" | "中文" => return "中".to_string(),
            "english" | "英文" => return "英".to_string(),
            "korean" | "韓文" => return "韓".to_string(),
            "japanese" | "日文" => return "日".to_string(),
            "translated" => has_translated = true,
            _ => {}
        }
    }
    if has_translated {
        "譯".to_string()
    } else {
        String::new()
    }
}

/// Convert UI language badge selector index (`0=Auto, 1=中, 2=日, 3=英, 4=韓, 5=無`)
/// into the persisted badge string.
pub fn resolve_language_badge_choice(choice_index: i32, tags: &[TagInput]) -> String {
    match choice_index {
        1 => "中".to_string(),
        2 => "日".to_string(),
        3 => "英".to_string(),
        4 => "韓".to_string(),
        5 => String::new(),
        _ => infer_language_badge_from_tags(tags),
    }
}

/// Map an existing stored `language_badge` string to the UI selector index (`0..=5`).
pub fn language_badge_to_choice_index(badge: &str, tags: &[TagInput]) -> i32 {
    let trimmed = badge.trim();
    let inferred = infer_language_badge_from_tags(tags);
    if trimmed == inferred {
        return 0; // Matches Auto
    }
    match trimmed {
        "中" => 1,
        "日" => 2,
        "英" => 3,
        "韓" => 4,
        "" => 5,
        _ => 0,
    }
}

/// Build deduplicated, bilingual tag suggestions for the visual metadata editor.
///
/// Combines library DB matches (popular or autocomplete), built-in presets for `Language`/`Category`,
/// and EhTagTranslation dictionary entries (searching both English and Chinese labels), while
/// excluding tags already present on the book.
pub fn build_tag_suggestions(
    selected_ns: TagNamespace,
    query: &str,
    existing_tags: &[TagInput],
    db_matches: &[Tag],
    dict: Option<&TranslationDict>,
    limit: usize,
) -> Vec<Tag> {
    let existing: HashSet<(TagNamespace, String)> = existing_tags
        .iter()
        .map(|t| (t.namespace, t.name.trim().to_ascii_lowercase()))
        .collect();
    let mut seen: HashSet<(TagNamespace, String)> = HashSet::new();
    let mut out = Vec::with_capacity(limit);

    let trimmed = query.trim();
    let (explicit_ns, raw_term) = split_namespace_prefix(trimmed)
        .map(|(ns, rest)| (Some(ns), rest.trim()))
        .unwrap_or((None, trimmed));
    let target_ns = explicit_ns.unwrap_or(selected_ns);
    let term_lower = raw_term.to_ascii_lowercase();

    let mut try_push = |ns: TagNamespace, name: String, name_zh: String, count: i64| -> bool {
        if out.len() >= limit {
            return false;
        }
        let norm = name.trim().to_ascii_lowercase();
        if norm.is_empty()
            || existing.contains(&(ns, norm.clone()))
            || !seen.insert((ns, norm.clone()))
        {
            return true;
        }
        out.push(Tag {
            id: 0,
            namespace: ns,
            name: norm,
            name_zh,
            book_count: count,
        });
        out.len() < limit
    };

    // 1. Prioritize DB tags matching the target namespace
    for t in db_matches {
        if t.namespace == target_ns
            && !try_push(t.namespace, t.name.clone(), t.name_zh.clone(), t.book_count)
        {
            return out;
        }
    }

    // 2. Built-in presets for Language & Category
    let presets: &[(&str, &str)] = match target_ns {
        TagNamespace::Language => LANGUAGE_PRESETS,
        TagNamespace::Category => CATEGORY_PRESETS,
        _ => &[],
    };
    for &(en, zh) in presets {
        if (term_lower.is_empty()
            || en.contains(&term_lower)
            || zh.to_ascii_lowercase().contains(&term_lower))
            && !try_push(target_ns, en.to_string(), zh.to_string(), 0)
        {
            return out;
        }
    }

    // 3. Remaining DB matches across other namespaces (helpful when user searches without switching pill)
    if !term_lower.is_empty() && explicit_ns.is_none() {
        for t in db_matches {
            if t.namespace != target_ns
                && !try_push(t.namespace, t.name.clone(), t.name_zh.clone(), t.book_count)
            {
                return out;
            }
        }
    }

    // 4. EhTagTranslation dictionary matches when user is typing
    if !term_lower.is_empty()
        && let Some(d) = dict
    {
        let mut dict_hits: Vec<(bool, TagNamespace, &str, &str)> = Vec::new();
        for ((ns, en), zh) in d {
            if explicit_ns.is_some_and(|e| e != *ns) {
                continue;
            }
            let en_match = en.contains(&term_lower);
            let zh_match = zh.to_ascii_lowercase().contains(&term_lower);
            if en_match || zh_match {
                let preferred = *ns == target_ns;
                dict_hits.push((preferred, *ns, en.as_str(), zh.as_str()));
            }
        }
        dict_hits.sort_by(|a, b| {
            b.0.cmp(&a.0)
                .then_with(|| a.2.len().cmp(&b.2.len()))
                .then_with(|| a.2.cmp(b.2))
        });
        for (_, ns, en, zh) in dict_hits {
            if !try_push(ns, en.to_string(), zh.to_string(), 0) {
                break;
            }
        }
    }

    out
}

/// Auto-parse `raw_filename` via Tier 0 doujinshi parser and return `(parsed_title, added_tags, language_badge)`.
pub fn extract_draft_from_filename(
    raw_filename: &str,
    dict: Option<&TranslationDict>,
) -> (String, Vec<TagInput>, String) {
    let parsed = parse_doujin_filename(raw_filename);
    let mut tags = Vec::new();
    let mut seen: HashSet<(TagNamespace, String)> = HashSet::new();

    let mut push_tag = |ns: TagNamespace, raw: &str| {
        let t = resolve_tag_with_dict(ns, raw, dict);
        if !t.name.is_empty() && seen.insert((t.namespace, t.name.clone())) {
            tags.push(t);
        }
    };

    for artist in &parsed.artists {
        push_tag(TagNamespace::Artist, artist);
    }
    if let Some(ref group) = parsed.group {
        push_tag(TagNamespace::Group, group);
    }
    if let Some(ref parody) = parsed.parody {
        push_tag(TagNamespace::Parody, parody);
    }
    match parsed.language_badge.as_str() {
        "中" => {
            push_tag(TagNamespace::Language, "chinese");
            push_tag(TagNamespace::Language, "translated");
        }
        "英" => {
            push_tag(TagNamespace::Language, "english");
            push_tag(TagNamespace::Language, "translated");
        }
        "日" => push_tag(TagNamespace::Language, "japanese"),
        "韓" => {
            push_tag(TagNamespace::Language, "korean");
            push_tag(TagNamespace::Language, "translated");
        }
        _ => {}
    }

    (parsed.title, tags, parsed.language_badge)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn sample_dict() -> TranslationDict {
        let mut d = HashMap::new();
        d.insert((TagNamespace::Female, "glasses".to_string()), "眼鏡".to_string());
        d.insert((TagNamespace::Female, "maid".to_string()), "女僕".to_string());
        d.insert((TagNamespace::Artist, "unacchi".to_string()), "うなっち".to_string());
        d.insert((TagNamespace::Language, "chinese".to_string()), "中文".to_string());
        d
    }

    #[test]
    fn parses_single_batch_fullwidth_and_chinese_reverse_lookup() {
        let dict = sample_dict();
        let tags = parse_tag_entries(
            "眼鏡, artist:Unacchi，女性：女僕; language:chinese\nglasses",
            TagNamespace::Female,
            Some(&dict),
        );
        // "glasses" duplicates "眼鏡" -> must deduplicate to 4 items
        assert_eq!(tags.len(), 4);
        assert_eq!(tags[0].namespace, TagNamespace::Female);
        assert_eq!(tags[0].name, "glasses");
        assert_eq!(tags[0].name_zh.as_deref(), Some("眼鏡"));

        assert_eq!(tags[1].namespace, TagNamespace::Artist);
        assert_eq!(tags[1].name, "unacchi");
        assert_eq!(tags[1].name_zh.as_deref(), Some("うなっち"));

        assert_eq!(tags[2].namespace, TagNamespace::Female);
        assert_eq!(tags[2].name, "maid");
        assert_eq!(tags[2].name_zh.as_deref(), Some("女僕"));

        assert_eq!(tags[3].namespace, TagNamespace::Language);
        assert_eq!(tags[3].name, "chinese");
    }

    #[test]
    fn formats_batch_text_grouped_and_infers_language_badge() {
        let tags = vec![
            TagInput::new(TagNamespace::Female, "glasses"),
            TagInput::new(TagNamespace::Artist, "goma gorilla"),
            TagInput::new(TagNamespace::Language, "chinese"),
            TagInput::new(TagNamespace::Female, "maid"),
        ];
        let text = format_tags_for_batch_text(&tags);
        assert_eq!(
            text,
            "artist:goma gorilla\nfemale:glasses, female:maid\nlanguage:chinese"
        );
        assert_eq!(infer_language_badge_from_tags(&tags), "中");
        assert_eq!(resolve_language_badge_choice(0, &tags), "中");
        assert_eq!(resolve_language_badge_choice(2, &tags), "日");
        assert_eq!(resolve_language_badge_choice(5, &tags), "");
        assert_eq!(language_badge_to_choice_index("中", &tags), 0);
        assert_eq!(language_badge_to_choice_index("日", &tags), 2);
    }

    #[test]
    fn suggestions_rank_db_presets_and_dict_while_excluding_existing() {
        let dict = sample_dict();
        let existing = vec![TagInput::new(TagNamespace::Language, "chinese")];
        let lang_sugs = build_tag_suggestions(
            TagNamespace::Language,
            "",
            &existing,
            &[],
            Some(&dict),
            8,
        );
        // Must exclude existing "chinese" and still include built-in presets like "translated", "japanese"
        assert!(!lang_sugs.iter().any(|t| t.name == "chinese"));
        assert!(lang_sugs.iter().any(|t| t.name == "translated"));
        assert!(lang_sugs.iter().any(|t| t.name == "japanese"));

        // Typing Chinese "女僕" finds "female:maid" from EhTagTranslation dict even with empty DB
        let dict_sugs = build_tag_suggestions(
            TagNamespace::Female,
            "女僕",
            &[],
            &[],
            Some(&dict),
            8,
        );
        assert_eq!(dict_sugs.len(), 1);
        assert_eq!(dict_sugs[0].namespace, TagNamespace::Female);
        assert_eq!(dict_sugs[0].name, "maid");
        assert_eq!(dict_sugs[0].name_zh, "女僕");
    }

    #[test]
    fn extracts_title_artist_group_and_language_from_filename() {
        let dict = sample_dict();
        let (title, tags, lang) = extract_draft_from_filename(
            "(C103) [StarClub (Hoshino)] Moonlight Story (Blue Archive) [漢化].cbz",
            Some(&dict),
        );
        assert_eq!(title, "Moonlight Story");
        assert_eq!(lang, "中");
        assert!(tags.iter().any(|t| t.namespace == TagNamespace::Artist && t.name == "hoshino"));
        assert!(tags.iter().any(|t| t.namespace == TagNamespace::Group && t.name == "starclub"));
        assert!(tags.iter().any(|t| t.namespace == TagNamespace::Language && t.name == "chinese"));
    }
}
