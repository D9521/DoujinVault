//! Flexible JSON parser for user-defined third-party metadata endpoints.

use super::FetchedMetadata;
use super::parsers::{parse_ehentai_gdata_list_json, parse_nhentai_search_json};
use crate::error::MetadataError;
use crate::metadata::language_tag_to_badge;
use crate::model::{TagInput, TagNamespace};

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

    let items = extract_json_item_array(&root);
    let mut out = Vec::new();
    for val in items.into_iter().take(max_items) {
        if let Some(meta) = val
            .as_object()
            .and_then(|obj| parse_custom_item(obj, source_name))
        {
            out.push(meta);
        }
    }
    Ok(out)
}

fn extract_json_item_array(root: &serde_json::Value) -> Vec<&serde_json::Value> {
    if let Some(arr) = root.as_array() {
        return arr.iter().collect();
    }
    let Some(obj) = root.as_object() else {
        return Vec::new();
    };
    if let Some(arr) = obj
        .get("results")
        .or_else(|| obj.get("result"))
        .or_else(|| obj.get("items"))
        .or_else(|| obj.get("data"))
        .or_else(|| obj.get("galleries"))
        .and_then(|v| v.as_array())
    {
        return arr.iter().collect();
    }
    if obj.contains_key("title") {
        return vec![root];
    }
    Vec::new()
}

fn parse_custom_item(
    obj: &serde_json::Map<String, serde_json::Value>,
    source_name: &str,
) -> Option<FetchedMetadata> {
    let title = extract_string_field(obj, &["title", "name"]).unwrap_or_default();
    if title.is_empty() {
        return None;
    }
    let title_jp = extract_string_field(obj, &["title_jp", "title_jpn", "subtitle", "japanese"])
        .unwrap_or_default();
    let page_count = obj
        .get("page_count")
        .or_else(|| obj.get("pages"))
        .or_else(|| obj.get("num_pages"))
        .and_then(|v| {
            v.as_u64()
                .or_else(|| v.as_str().and_then(|s| s.parse::<u64>().ok()))
        })
        .and_then(|n| u32::try_from(n).ok())
        .unwrap_or(0);
    let source_url = extract_string_field(obj, &["source_url", "url", "link"]).unwrap_or_default();
    let cover_url = extract_string_field(obj, &["cover_url", "cover", "thumb"]).unwrap_or_default();
    let (tags, language_badge) = parse_custom_tags(obj);

    Some(FetchedMetadata {
        title,
        title_jp,
        page_count,
        cover_url,
        source_url,
        source_name: source_name.to_string(),
        language_badge,
        confidence: 50,
        visual_verified: false,
        tags,
    })
}

fn parse_custom_tags(obj: &serde_json::Map<String, serde_json::Value>) -> (Vec<TagInput>, String) {
    let mut tags = Vec::new();
    let mut language_badge = String::new();
    let Some(tag_arr) = obj.get("tags").and_then(|v| v.as_array()) else {
        return (tags, language_badge);
    };

    for t in tag_arr {
        let Some((ns, name)) = parse_single_custom_tag(t) else {
            continue;
        };
        if ns == TagNamespace::Language
            && let Some(badge) = language_tag_to_badge(&name)
            && (badge == "中" || language_badge.is_empty())
        {
            language_badge = badge.to_string();
        }
        tags.push(TagInput::new(ns, name));
    }
    (tags, language_badge)
}

fn parse_single_custom_tag(val: &serde_json::Value) -> Option<(TagNamespace, String)> {
    if let Some(s) = val.as_str() {
        return Some(match s.split_once(':') {
            Some((ns_s, name)) => (
                TagNamespace::from_str_loose(ns_s).unwrap_or(TagNamespace::Mixed),
                name.to_string(),
            ),
            None => (TagNamespace::Mixed, s.to_string()),
        });
    }
    let tobj = val.as_object()?;
    let name = extract_string_field(tobj, &["name", "tag"])?;
    let ns_s = extract_string_field(tobj, &["namespace", "type"]).unwrap_or_default();
    let ns = TagNamespace::from_str_loose(&ns_s).unwrap_or(TagNamespace::Mixed);
    Some((ns, name))
}

fn extract_string_field(
    obj: &serde_json::Map<String, serde_json::Value>,
    keys: &[&str],
) -> Option<String> {
    for k in keys {
        let Some(v) = obj.get(*k) else {
            continue;
        };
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
    None
}
