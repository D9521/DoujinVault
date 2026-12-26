//! Tier 2 smart multi-source metadata engine (`ureq`, zero `tokio`).
//!
//! Supported sources:
//! 1. **nhentai API v2** (`/api/v2/search` + `/api/v2/galleries/{id}` hydration) with official
//!    user API Key (`Authorization: Key <key>`), smart title cleaning, full page-1 candidate
//!    scoring (25 items), and cancel-aware exponential backoff on 429/transient errors.
//! 2. **E-Hentai Public API** (built-in fallback): exact cover SHA-1 hash search
//!    (`?f_shash=...&fs_exp=on&f_sh=on`) with high-confidence hash scoring + title search
//!    (`?f_search=...&f_sh=on&f_cats=0`) + batched `api.e-hentai.org/api.php` (`gdata`, up to 25).
//! 3. **User-Defined Third-Party Sources**: configurable URL templates (`{query}`, `{sha1}`)
//!    with optional API key supporting nhentai-like, E-Hentai-like, or generic JSON responses.

mod ehentai;
mod http;
mod nhentai;
mod parsers;
mod parsers_custom;
mod query;
mod scoring;

#[cfg(test)]
mod tests;

pub use ehentai::{
    fetch_ehentai_gdata_batch, lookup_ehentai_links, search_custom_source,
    search_ehentai_candidates, search_ehentai_candidates_with_options,
};
pub use http::{sleep_cancelable, test_network_connectivity};
pub use nhentai::{
    smart_search_nhentai, smart_search_nhentai_with_aliases, smart_search_nhentai_with_options,
};
pub use parsers::{
    parse_ehentai_gdata_json, parse_ehentai_gdata_list_json, parse_ehentai_links_from_html,
    parse_nhentai_gallery_json, parse_nhentai_search_json, parse_nhentai_search_page_json,
};
pub use parsers_custom::parse_custom_source_json;
pub use query::{
    build_nhentai_structured_queries, build_smart_queries, extract_nhentai_id, format_auth_header,
    is_config_fatal_error, parse_online_reference, sanitize_nhentai_text_query,
};
pub use scoring::{score_candidate, score_candidate_detailed};

pub(crate) use ehentai::{fetch_ehentai_gdata, lookup_ehentai_links_with_agent};
pub(crate) use http::build_agent;
pub(crate) use nhentai::smart_search_nhentai_with_agent;

use crate::error::MetadataError;
use crate::model::{BatchIntervalPreset, ProxyMode, TagInput};
use std::collections::HashMap;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OnlineFetchConfig {
    pub nhentai_api_key: Option<String>,
    pub proxy_mode: ProxyMode,
    pub proxy_url: Option<String>,
    pub interval_preset: BatchIntervalPreset,
}

impl OnlineFetchConfig {
    pub fn from_settings(api_key: &str, proxy_mode: ProxyMode, proxy: &str) -> Self {
        Self::from_settings_with_interval(api_key, proxy_mode, proxy, BatchIntervalPreset::Standard)
    }

    pub fn from_settings_with_interval(
        api_key: &str,
        proxy_mode: ProxyMode,
        proxy: &str,
        interval_preset: BatchIntervalPreset,
    ) -> Self {
        Self {
            nhentai_api_key: (!api_key.trim().is_empty()).then(|| api_key.trim().to_string()),
            proxy_mode,
            proxy_url: (!proxy.trim().is_empty()).then(|| proxy.trim().to_string()),
            interval_preset,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub enum OnlineReference {
    Nhentai { id: u64 },
    EHentai { gid: u64, token: String },
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct FetchedMetadata {
    pub title: String,
    pub title_jp: String,
    pub page_count: u32,
    pub cover_url: String,
    pub source_url: String,
    pub source_name: String,
    pub language_badge: String,
    pub confidence: u8,
    pub tags: Vec<TagInput>,
}

#[derive(Debug, Clone, Copy)]
pub struct MatchContext<'a> {
    pub local_title_norm: &'a str,
    pub local_pages: u32,
    pub local_artists: &'a [String],
    pub local_lang: &'a str,
    pub hash_matched: bool,
}

#[derive(Debug, Clone, Default)]
pub struct EhLinkLookup {
    pub pairs: Vec<(u64, String)>,
    pub hash_matched: bool,
}

/// Self-learned Japanese -> Romaji artist/group alias dictionary built from already-matched
/// books in the user's library (used to build accurate `artist:"..." pages:>=X pages:<=Y`
/// fallback queries on nhentai v2 when CJK full-text search fails).
#[derive(Debug, Clone, Default)]
pub struct ArtistAliasMap {
    pub artist_aliases: HashMap<String, Vec<String>>,
    pub group_aliases: HashMap<String, Vec<String>>,
}

impl ArtistAliasMap {
    pub fn resolve_romaji_artists(&self, local_names: &[String]) -> Vec<String> {
        let mut out = collect_alias_matches(&self.artist_aliases, local_names);
        for name in local_names {
            let trimmed = name.trim();
            if is_usable_ascii_artist(trimmed) {
                push_unique_ci(&mut out, trimmed.to_ascii_lowercase());
            }
        }
        out
    }

    pub fn resolve_romaji_groups(&self, local_names: &[String]) -> Vec<String> {
        collect_alias_matches(&self.group_aliases, local_names)
    }

    pub fn expand_artists(&self, local_names: &[String]) -> Vec<String> {
        let mut out: Vec<String> = local_names.to_vec();
        for extra in self
            .resolve_romaji_artists(local_names)
            .into_iter()
            .chain(self.resolve_romaji_groups(local_names))
        {
            push_unique_ci(&mut out, extra);
        }
        out
    }
}

pub(super) fn is_usable_ascii_artist(trimmed: &str) -> bool {
    trimmed.len() >= 2
        && trimmed.is_ascii()
        && !trimmed
            .chars()
            .all(|c| c.is_ascii_digit() || c == '.' || c == '-')
}

pub(super) fn push_unique_ci(list: &mut Vec<String>, item: String) {
    if !item.is_empty() && !list.iter().any(|e| e.eq_ignore_ascii_case(&item)) {
        list.push(item);
    }
}

fn collect_alias_matches(
    table: &HashMap<String, Vec<String>>,
    local_names: &[String],
) -> Vec<String> {
    let mut out = Vec::new();
    for name in local_names {
        let key = name.trim().to_ascii_lowercase();
        if key.is_empty() {
            continue;
        }
        let Some(list) = table.get(&key) else {
            continue;
        };
        for alias in list {
            push_unique_ci(&mut out, alias.clone());
        }
    }
    out
}

/// Fetch exact metadata by nhentai code/URL or E-Hentai URL.
pub fn fetch_by_reference(
    input: &str,
    cfg: &OnlineFetchConfig,
) -> Result<FetchedMetadata, MetadataError> {
    let reference = parse_online_reference(input)?;
    let agent = build_agent(cfg)?;

    match reference {
        OnlineReference::Nhentai { id } => {
            let url = format!("https://nhentai.net/api/v2/galleries/{id}");
            let body = http::get_nhentai_v2_json(
                &agent,
                &url,
                cfg.nhentai_api_key.as_deref(),
                cfg.interval_preset,
                None,
            )?;
            let mut meta = parse_nhentai_gallery_json(&body)?;
            meta.confidence = 100;
            Ok(meta)
        }
        OnlineReference::EHentai { gid, token } => {
            let mut list =
                ehentai::fetch_ehentai_gdata(&agent, &[(gid, token)], cfg.interval_preset, None)?;
            let mut meta = list
                .pop()
                .ok_or_else(|| MetadataError::Parse("E-Hentai 查無對應畫廊".to_string()))?;
            meta.confidence = 100;
            Ok(meta)
        }
    }
}
