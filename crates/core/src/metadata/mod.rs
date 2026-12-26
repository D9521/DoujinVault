//! Three-tier metadata engine:
//! - Tier 0: Zero-latency local doujinshi filename & EPUB OPF parser
//! - Tier 1: Offline batch matcher against E-Hentai `api_dump.sqlite`
//! - Tier 2: On-demand single-book fetcher (nhentai / E-Hentai URL or 6-digit code)
//! - Localization: EhTagTranslation `db.text.json` loader

pub mod batch_matcher;
pub mod editor;
pub mod eh_translation;
pub mod filename_parser;
pub mod offline_db;
pub mod online_fetcher;
pub mod proxy;

use crate::model::{TagInput, TagNamespace};
use std::collections::HashMap;

/// Map a canonical or Chinese language tag name to a 1-character cover card badge.
pub fn language_tag_to_badge(raw: &str) -> Option<&'static str> {
    match raw.trim().to_ascii_lowercase().as_str() {
        "chinese" | "中文" => Some("中"),
        "english" | "英文" => Some("英"),
        "korean" | "韓文" => Some("韓"),
        "japanese" | "日文" => Some("日"),
        _ => None,
    }
}

/// Populate `name_zh` on tags from an EhTagTranslation lookup dictionary.
pub fn apply_translation_dict(
    tags: &mut [TagInput],
    dict: &HashMap<(TagNamespace, String), String>,
) {
    for tag in tags {
        if let Some(zh) = dict.get(&(tag.namespace, tag.name.clone())) {
            tag.name_zh = Some(zh.clone());
        }
    }
}
