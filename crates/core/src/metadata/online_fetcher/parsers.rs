//! Pure JSON & HTML parsers for nhentai API v1/v2 and E-Hentai responses.

use super::FetchedMetadata;
use crate::error::MetadataError;
use crate::metadata::language_tag_to_badge;
use crate::model::{TagInput, TagNamespace};
use serde::Deserialize;
use std::collections::HashSet;

#[derive(Debug, Deserialize)]
struct NhGallery {
    id: serde_json::Value,
    #[serde(default)]
    media_id: Option<String>,
    #[serde(default)]
    title: Option<NhTitle>,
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

fn resolve_nh_cover_url(
    cover: Option<NhImageObj>,
    thumbnail: Option<serde_json::Value>,
    media_id: Option<String>,
) -> String {
    let cover_path = cover.and_then(|c| c.path).or_else(|| match thumbnail {
        Some(serde_json::Value::String(s)) => Some(s),
        Some(serde_json::Value::Object(map)) => map
            .get("path")
            .and_then(|v| v.as_str())
            .map(ToString::to_string),
        _ => None,
    });
    if let Some(path) = cover_path.filter(|s| !s.trim().is_empty()) {
        if path.starts_with("http://") || path.starts_with("https://") {
            return path;
        }
        return format!("https://t.nhentai.net/{}", path.trim_start_matches('/'));
    }
    media_id
        .map(|mid| format!("https://t.nhentai.net/galleries/{mid}/cover.jpg"))
        .unwrap_or_default()
}

fn update_language_badge(badge: &mut String, tag_name: &str) {
    let Some(candidate) = language_tag_to_badge(tag_name) else {
        return;
    };
    if candidate == "中" || badge.is_empty() {
        *badge = candidate.to_string();
    }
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
    let cover_url = resolve_nh_cover_url(g.cover, g.thumbnail, g.media_id);
    let source_url = format!("https://nhentai.net/g/{id_str}/");

    let mut language_badge = String::new();
    let mut tags = Vec::with_capacity(g.tags.len());
    for t in g.tags {
        let ns = TagNamespace::from_str_loose(&t.tag_type).unwrap_or(TagNamespace::Other);
        if ns == TagNamespace::Language {
            update_language_badge(&mut language_badge, &t.name);
        }
        tags.push(TagInput::new(ns, t.name));
    }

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
        visual_verified: false,
        tags,
    }
}

pub(super) fn infer_language_from_titles(en_title: &str, jp_title: &str) -> String {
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

pub fn parse_ehentai_gdata_list_json(
    json_str: &str,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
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
        out.push(convert_eh_gallery(g));
    }
    Ok(out)
}

fn convert_eh_gallery(g: EhGalleryMeta) -> FetchedMetadata {
    let mut tags = Vec::with_capacity(g.tags.len() + 1);
    let mut language_badge = String::new();
    for raw in g.tags {
        if let Some((ns_s, val)) = raw.split_once(':') {
            let ns = TagNamespace::from_str_loose(ns_s).unwrap_or(TagNamespace::Other);
            if ns == TagNamespace::Language {
                update_language_badge(&mut language_badge, val);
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
    FetchedMetadata {
        title: clean_title,
        title_jp: clean_title_jp,
        page_count: g.filecount.parse::<u32>().unwrap_or(0),
        cover_url: g.thumb,
        source_url: format!("https://e-hentai.org/g/{}/{}/", g.gid, g.token),
        source_name: "E-Hentai".to_string(),
        language_badge,
        confidence: 50,
        visual_verified: false,
        tags,
    }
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
pub fn parse_ehentai_links_from_html(html: &str, max_items: usize) -> Vec<(u64, String)> {
    let mut results = Vec::new();
    let mut seen = HashSet::new();

    for needle in [
        "e-hentai.org/g/",
        "exhentai.org/g/",
        "href=\"/g/",
        "href='/g/",
    ] {
        let mut rest = html;
        while let Some(pos) = rest.find(needle) {
            rest = &rest[pos + needle.len()..];
            let Some((gid, tok)) = parse_gid_token_prefix(rest) else {
                continue;
            };
            if seen.insert(gid) {
                results.push((gid, tok));
                if results.len() >= max_items {
                    return results;
                }
            }
        }
    }
    results
}

fn parse_gid_token_prefix(rest: &str) -> Option<(u64, String)> {
    let mut segs = rest.split(['/', '"', '\'', ' ', '<', '>', '?']);
    let (gid_s, tok_s) = (segs.next()?, segs.next()?);
    let gid = gid_s.parse::<u64>().ok()?;
    if !(8..=16).contains(&tok_s.len()) || !tok_s.chars().all(|c| c.is_ascii_hexdigit()) {
        return None;
    }
    Some((gid, tok_s.to_ascii_lowercase()))
}
