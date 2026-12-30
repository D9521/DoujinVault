//! Language, edition, date, event, and noise bracket classifiers.

use crate::model::{TagInput, TagNamespace};

#[derive(Clone, Copy)]
enum FlagLanguage {
    Chinese,
    English,
    Japanese,
    Korean,
}

fn detect_flag_language(raw: &str, low: &str) -> Option<FlagLanguage> {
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
        return Some(FlagLanguage::Chinese);
    }
    if low == "english"
        || (low.contains("eng") && low.contains("trans"))
        || raw.contains("英訳")
        || raw.contains("英譯")
    {
        return Some(FlagLanguage::English);
    }
    if low == "japanese" || raw == "日文" || raw == "生肉" {
        return Some(FlagLanguage::Japanese);
    }
    if low == "korean" || raw.contains("韓") || raw.contains("韩") {
        return Some(FlagLanguage::Korean);
    }
    None
}

fn is_uncensored_flag(raw: &str, low: &str) -> bool {
    low.contains("uncensored")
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
}

fn is_digital_flag(raw: &str, low: &str) -> bool {
    low == "digital"
        || low == "dl"
        || low == "dl版"
        || raw.contains("電子版")
        || raw.contains("电子版")
}

fn is_full_color_flag(raw: &str, low: &str) -> bool {
    low.contains("full color") || raw.contains("全彩") || raw.contains("上色")
}

fn is_status_flag(raw: &str, low: &str) -> bool {
    low == "ongoing"
        || low == "incomplete"
        || raw.contains("未完")
        || raw.contains("合集")
        || raw.contains("進行中")
        || raw.contains("进行中")
}

pub(super) fn classify_flag_tag(
    raw: &str,
    tags: &mut Vec<TagInput>,
    lang_badge: &mut String,
) -> bool {
    let low = raw.to_ascii_lowercase();
    let mut matched = false;

    if let Some(lang) = detect_flag_language(raw, &low) {
        apply_flag_language(lang, tags, lang_badge);
        matched = true;
    }
    if is_uncensored_flag(raw, &low) {
        tags.push(TagInput::new(TagNamespace::Other, "uncensored"));
        matched = true;
    }
    if is_digital_flag(raw, &low) {
        tags.push(TagInput::new(TagNamespace::Other, "digital"));
        matched = true;
    }
    if is_full_color_flag(raw, &low) {
        tags.push(TagInput::new(TagNamespace::Other, "full color"));
        matched = true;
    }
    if is_status_flag(raw, &low) {
        tags.push(TagInput::new(TagNamespace::Other, raw));
        matched = true;
    }

    matched
}

fn apply_flag_language(lang: FlagLanguage, tags: &mut Vec<TagInput>, lang_badge: &mut String) {
    match lang {
        FlagLanguage::Chinese => {
            *lang_badge = "中".to_string();
            tags.push(TagInput::new(TagNamespace::Language, "chinese"));
            tags.push(TagInput::new(TagNamespace::Language, "translated"));
        }
        FlagLanguage::English => {
            if lang_badge.is_empty() {
                *lang_badge = "英".to_string();
            }
            tags.push(TagInput::new(TagNamespace::Language, "english"));
        }
        FlagLanguage::Japanese => {
            if lang_badge.is_empty() {
                *lang_badge = "日".to_string();
            }
            tags.push(TagInput::new(TagNamespace::Language, "japanese"));
        }
        FlagLanguage::Korean => {
            if lang_badge.is_empty() {
                *lang_badge = "韓".to_string();
            }
            tags.push(TagInput::new(TagNamespace::Language, "korean"));
        }
    }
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
    let digits: String = trimmed.chars().filter(char::is_ascii_digit).collect();
    (digits.len() == 6 || digits.len() == 8)
        && (digits.starts_with("19") || digits.starts_with("20"))
}

/// Returns `true` when the text inside a bracket is a known scanlation / edition / language /
/// date / publication noise marker rather than part of the work's actual title or circle/artist name.
pub(crate) fn is_noise_or_flag_bracket(raw: &str) -> bool {
    let trimmed = raw.trim();
    if trimmed.is_empty() || looks_like_date_bracket(trimmed) {
        return true;
    }
    let low = trimmed.to_ascii_lowercase();
    if detect_flag_language(trimmed, &low).is_some()
        || is_uncensored_flag(trimmed, &low)
        || is_digital_flag(trimmed, &low)
        || is_full_color_flag(trimmed, &low)
        || is_status_flag(trimmed, &low)
    {
        return true;
    }
    low == "translated"
        || low == "raw"
        || low == "scan"
        || low == "2d-market"
        || low.contains("scanlat")
        || low.contains("repack")
        || looks_like_release_code(trimmed)
        || trimmed == "单行本"
        || trimmed == "単行本"
        || trimmed == "成年コミック"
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
        || trimmed.contains("重嵌")
        || trimmed.contains("沒有漢化")
        || trimmed.contains("没有汉化")
        || trimmed.contains("匯總")
        || trimmed.contains("汇总")
        || trimmed.contains("無白碼")
        || trimmed.contains("无白码")
        || trimmed.contains("無白码")
}

fn looks_like_release_code(s: &str) -> bool {
    let trimmed = s.trim();
    // Patterns like `MJK-17-Z576`, `MJK-18-T1222`
    let mut parts = trimmed.split('-');
    let (Some(p0), Some(p1), Some(p2), None) =
        (parts.next(), parts.next(), parts.next(), parts.next())
    else {
        return false;
    };
    p0.len() >= 2
        && p0.len() <= 5
        && p0.chars().all(|c| c.is_ascii_alphabetic())
        && p1.len() == 2
        && p1.chars().all(|c| c.is_ascii_digit())
        && p2.len() >= 3
        && p2.chars().all(|c| c.is_ascii_alphanumeric())
}

pub(crate) fn looks_like_date_token(s: &str) -> bool {
    looks_like_date_bracket(s)
        || (s.len() == 4
            && s.chars().all(|c| c.is_ascii_digit())
            && (s.starts_with("19") || s.starts_with("20")))
}

pub(super) fn looks_like_event(s: &str) -> bool {
    let low = s.to_ascii_lowercase();
    (low.starts_with('c') && low.len() >= 2 && low[1..].chars().all(|c| c.is_ascii_digit()))
        || (low.starts_with("ac") && low.len() >= 3 && low[2..].chars().all(|c| c.is_ascii_digit()))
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
        || s.contains("月号")
        || s.contains("月號")
        || s == "同人誌"
}
