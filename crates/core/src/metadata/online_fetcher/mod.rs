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
mod kana;
mod nhentai;
mod parsers;
mod parsers_custom;
mod query;
mod rerank;
mod scoring;
mod visual;

#[cfg(test)]
mod tests;

pub use ehentai::{
    fetch_ehentai_gdata_batch, lookup_ehentai_links, search_custom_source,
    search_ehentai_by_keyword, search_ehentai_candidates, search_ehentai_candidates_interactive,
    search_ehentai_candidates_with_cover, search_ehentai_candidates_with_options,
};
pub use http::{sleep_cancelable, test_network_connectivity};
pub use kana::{kana_to_romaji, kana_to_romaji_variants};
pub use nhentai::{
    NhentaiSearchRequest, search_nhentai_by_keyword, search_nhentai_interactive,
    smart_search_nhentai, smart_search_nhentai_with_aliases, smart_search_nhentai_with_cover,
    smart_search_nhentai_with_options,
};
pub use parsers::{
    parse_ehentai_gdata_json, parse_ehentai_gdata_list_json, parse_ehentai_links_from_html,
    parse_nhentai_gallery_json, parse_nhentai_search_json, parse_nhentai_search_page_json,
};
pub use parsers_custom::parse_custom_source_json;
pub use query::{
    build_nhentai_structured_queries, build_smart_queries, extract_censored_clean_segment,
    extract_nhentai_id, format_auth_header, is_config_fatal_error, normalize_artists,
    normalize_fullwidth_text, parse_online_reference, sanitize_nhentai_text_query,
};
pub use rerank::rerank_candidates;
pub use scoring::{
    candidate_has_hanzi, has_hanzi, score_candidate, score_candidate_detailed,
    sort_candidates_prefer_hanzi,
};
pub use visual::{CoverFingerprint, VisualMatchScore};

pub(crate) use ehentai::{fetch_ehentai_gdata, lookup_ehentai_links_with_agent};
pub(crate) use http::build_agent;
pub(crate) use nhentai::smart_search_nhentai_with_agent;
pub(crate) use rerank::{
    PoolIdfIndex, TitleEvaluation, VolumeRelation, canonical_title_norm, check_volume_relation,
    continuous_page_score, evaluate_title_piece, extract_weighted_features, fold_hanzi_char,
    fold_hanzi_variants, is_volume_one_equivalent, split_bilingual_pieces,
};
pub(crate) use scoring::language_priority_rank;
pub(crate) use visual::{search_saucenao_by_cover, verify_candidates_visually};

use crate::error::MetadataError;
use crate::model::{BatchIntervalPreset, ProxyMode, TagInput};
use std::collections::HashMap;

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct OnlineFetchConfig {
    pub nhentai_api_key: Option<String>,
    pub saucenao_api_key: Option<String>,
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
            saucenao_api_key: None,
            proxy_mode,
            proxy_url: (!proxy.trim().is_empty()).then(|| proxy.trim().to_string()),
            interval_preset,
        }
    }

    pub fn with_saucenao_api_key(mut self, key: &str) -> Self {
        self.saucenao_api_key = (!key.trim().is_empty()).then(|| key.trim().to_string());
        self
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
    pub visual_verified: bool,
    pub tags: Vec<TagInput>,
}

impl FetchedMetadata {
    /// Returns `true` when this candidate came from a nhentai search listing without full
    /// gallery tags hydrated yet and should be fetched via `/api/v2/galleries/{id}` before apply.
    pub fn needs_tag_hydration(&self) -> bool {
        self.tags.is_empty() && extract_nhentai_id(&self.source_url).is_some()
    }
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
    pub(super) fn has_learned_alias(&self, name: &str) -> bool {
        let key = name.trim().to_ascii_lowercase();
        !key.is_empty()
            && (self.artist_aliases.contains_key(&key) || self.group_aliases.contains_key(&key))
    }

    pub(super) fn resolve_learned_artist_aliases(&self, local_names: &[String]) -> Vec<String> {
        let normalized = normalize_artists(local_names);
        collect_alias_matches(&self.artist_aliases, &normalized)
    }

    pub fn resolve_romaji_artists(&self, local_names: &[String]) -> Vec<String> {
        let normalized = normalize_artists(local_names);
        let mut out = collect_alias_matches(&self.artist_aliases, &normalized);
        for name in &normalized {
            let trimmed = name.trim();
            if is_usable_ascii_artist(trimmed) {
                push_unique_ci(&mut out, trimmed.to_ascii_lowercase());
            } else if !self.has_learned_alias(trimmed) {
                for romaji in kana_to_romaji_variants(trimmed) {
                    if is_usable_ascii_artist(&romaji) {
                        push_unique_ci(&mut out, romaji);
                    }
                }
            }
        }
        out
    }

    pub fn resolve_romaji_groups(&self, local_names: &[String]) -> Vec<String> {
        let normalized = normalize_artists(local_names);
        collect_alias_matches(&self.group_aliases, &normalized)
    }

    pub fn expand_artists(&self, local_names: &[String]) -> Vec<String> {
        let mut out = normalize_artists(local_names);
        for extra in self
            .resolve_romaji_artists(&out)
            .into_iter()
            .chain(self.resolve_romaji_groups(&out))
        {
            push_unique_ci(&mut out, extra);
        }
        out
    }

    /// Dynamically teach a Japanese/local artist or circle -> Romaji alias discovered
    /// from a live nhentai/E-Hentai match during a batch run.
    pub fn record_match_aliases(&mut self, local_names: &[String], matched_tags: &[TagInput]) {
        let romaji_artists: Vec<String> = matched_tags
            .iter()
            .filter(|t| t.namespace == crate::model::TagNamespace::Artist)
            .map(|t| t.name.trim().to_ascii_lowercase())
            .filter(|n| is_usable_ascii_artist(n))
            .collect();
        let romaji_groups: Vec<String> = matched_tags
            .iter()
            .filter(|t| t.namespace == crate::model::TagNamespace::Group)
            .map(|t| t.name.trim().to_ascii_lowercase())
            .filter(|n| is_usable_ascii_artist(n))
            .collect();
        if romaji_artists.is_empty() && romaji_groups.is_empty() {
            return;
        }
        for local in local_names {
            let key = local.trim().to_ascii_lowercase();
            if key.chars().count() < 2 || key.is_ascii() {
                continue;
            }
            if romaji_artists.len() == 1 {
                let entry = self.artist_aliases.entry(key.clone()).or_default();
                push_unique_ci(entry, romaji_artists[0].clone());
            }
            if romaji_groups.len() == 1 {
                let entry = self.group_aliases.entry(key).or_default();
                push_unique_ci(entry, romaji_groups[0].clone());
            }
        }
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
    fetch_online_reference_with_agent(&agent, &reference, cfg, None)
}

pub(crate) fn fetch_online_reference_with_agent(
    agent: &ureq::Agent,
    reference: &OnlineReference,
    cfg: &OnlineFetchConfig,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<FetchedMetadata, MetadataError> {
    match reference {
        OnlineReference::Nhentai { id } => {
            let url = format!("https://nhentai.net/api/v2/galleries/{id}");
            let body = http::get_nhentai_v2_json(
                agent,
                &url,
                cfg.nhentai_api_key.as_deref(),
                cfg.interval_preset,
                cancel,
            )?;
            let mut meta = parse_nhentai_gallery_json(&body)?;
            meta.confidence = 100;
            Ok(meta)
        }
        OnlineReference::EHentai { gid, token } => {
            let mut list = ehentai::fetch_ehentai_gdata(
                agent,
                &[(*gid, token.clone())],
                cfg.interval_preset,
                cancel,
            )?;
            let mut meta = list
                .pop()
                .ok_or_else(|| MetadataError::Parse("E-Hentai 查無對應畫廊".to_string()))?;
            meta.confidence = 100;
            Ok(meta)
        }
    }
}

/// Optional SauceNAO reverse image search ("以圖搜圖") fallback: uploads a compact cover JPEG,
/// hydrates direct nhentai/E-Hentai links or searches nhentai using discovered Kanji titles,
/// and prioritizes Hanzi-titled editions.
#[allow(clippy::too_many_arguments)]
pub fn search_by_cover_saucenao(
    cover_path: &std::path::Path,
    local_pages: u32,
    local_lang: &str,
    aliases: Option<&ArtistAliasMap>,
    cfg: &OnlineFetchConfig,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    let agent = build_agent(cfg)?;
    search_by_cover_saucenao_with_agent(
        &agent,
        cover_path,
        local_pages,
        local_lang,
        aliases,
        cfg,
        cancel,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn search_by_cover_saucenao_with_agent(
    agent: &ureq::Agent,
    cover_path: &std::path::Path,
    local_pages: u32,
    local_lang: &str,
    aliases: Option<&ArtistAliasMap>,
    cfg: &OnlineFetchConfig,
    cancel: Option<&std::sync::atomic::AtomicBool>,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    let Some(ref api_key) = cfg.saucenao_api_key else {
        return Ok(Vec::new());
    };
    if !cover_path.is_file() {
        return Ok(Vec::new());
    }
    let hints = search_saucenao_by_cover(agent, cover_path, api_key, cfg.interval_preset, cancel)?;
    let local_fp = CoverFingerprint::from_file(cover_path);
    let mut results = Vec::new();

    for reference in hints.references.iter().take(2) {
        if let Ok(mut meta) = fetch_online_reference_with_agent(agent, reference, cfg, cancel) {
            meta.confidence = 92;
            results.push(meta);
        }
    }

    if !results.iter().any(candidate_has_hanzi)
        && let Some(title_hint) = hints.title_hints.first()
        && let Ok(nh_list) = smart_search_nhentai_with_agent(
            agent,
            title_hint,
            &hints.artist_hints,
            local_pages,
            local_lang,
            aliases,
            local_fp.as_ref(),
            cfg,
            cancel,
            1,
        )
    {
        for item in nh_list {
            if !results.iter().any(|r| r.source_url == item.source_url) {
                results.push(item);
            }
        }
    }

    sort_candidates_prefer_hanzi(&mut results, local_lang);
    results.truncate(3);
    Ok(results)
}
