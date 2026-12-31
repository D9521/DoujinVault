//! E-Hentai hash/title lookup, batched `gdata` hydration, and custom third-party sources.

use super::http::{
    MAX_JSON_BODY_BYTES, RateHost, build_agent, enforce_host_rate_limit, get_ehentai_html,
    is_cancelled, post_ehentai_gdata_body, read_bounded_body,
};
use super::parsers::{parse_ehentai_gdata_list_json, parse_ehentai_links_from_html};
use super::parsers_custom::parse_custom_source_json;
use super::query::{
    build_smart_queries, format_auth_header, normalize_artists, percent_encode_query,
};
use super::rerank::{canonical_title_norm, rerank_candidates};
use super::scoring::sort_candidates_prefer_hanzi;
use super::visual::{CoverFingerprint, verify_candidates_visually};
use super::{EhLinkLookup, FetchedMetadata, MatchContext, OnlineFetchConfig};
use crate::error::MetadataError;
use crate::model::{BatchIntervalPreset, CustomMetadataSource};
use std::collections::HashSet;
use std::sync::atomic::AtomicBool;

const EH_GDATA_MAX_BATCH: usize = 25;
const CUSTOM_INTERACTIVE_MAX_RESULTS: usize = 20;

/// Built-in fallback: search E-Hentai via exact cover SHA-1 hash first (high confidence >= 75),
/// then title search (`&f_sh=on&f_cats=0`), and hydrate complete tags via `api.e-hentai.org/api.php`.
pub fn search_ehentai_candidates(
    title: &str,
    cover_sha1: &str,
    local_pages: u32,
    artists: &[String],
    cfg: &OnlineFetchConfig,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    search_ehentai_candidates_with_options(title, cover_sha1, local_pages, artists, "", cfg, None)
}

/// Cancel-aware E-Hentai candidate search with explicit cover SHA-1 hash scoring and language hint.
pub fn search_ehentai_candidates_with_options(
    title: &str,
    cover_sha1: &str,
    local_pages: u32,
    artists: &[String],
    local_lang: &str,
    cfg: &OnlineFetchConfig,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    search_ehentai_candidates_with_cover(
        title,
        cover_sha1,
        local_pages,
        artists,
        local_lang,
        None,
        cfg,
        cancel,
    )
}

/// Cancel-aware E-Hentai candidate search with optional perceptual cover visual verification
/// and Hanzi title prioritization.
#[allow(clippy::too_many_arguments)]
pub fn search_ehentai_candidates_with_cover(
    title: &str,
    cover_sha1: &str,
    local_pages: u32,
    artists: &[String],
    local_lang: &str,
    local_cover: Option<&CoverFingerprint>,
    cfg: &OnlineFetchConfig,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    let req = super::NhentaiSearchRequest {
        title,
        extra_titles: &[],
        artists,
        local_pages,
        local_lang,
        aliases: None,
        local_cover,
        hydrate_limit: 3,
        max_results: 3,
    };
    search_ehentai_candidates_interactive(&req, cover_sha1, cfg, cancel)
}

/// Interactive single-book E-Hentai search returning all ranked candidates (up to 25).
pub fn search_ehentai_candidates_interactive(
    req: &super::NhentaiSearchRequest<'_>,
    cover_sha1: &str,
    cfg: &OnlineFetchConfig,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    let agent = build_agent(cfg)?;
    let lookup = lookup_ehentai_links_with_agent(
        &agent,
        req.title,
        cover_sha1,
        req.artists,
        cfg.interval_preset,
        cancel,
    )?;
    if lookup.pairs.is_empty() {
        return Ok(Vec::new());
    }

    let mut list = fetch_ehentai_gdata(&agent, &lookup.pairs, cfg.interval_preset, cancel)?;
    let norm_artists = normalize_artists(req.artists);
    let local_norm = canonical_title_norm(req.title);
    let score_ctx = MatchContext {
        local_title_norm: &local_norm,
        local_pages: req.local_pages,
        local_artists: &norm_artists,
        local_lang: req.local_lang,
        hash_matched: lookup.hash_matched,
    };

    rerank_candidates(&mut list, &score_ctx, req.extra_titles);
    if let Some(fp) = req.local_cover
        && !lookup.hash_matched
        && !list.iter().any(|c| c.confidence >= 88)
    {
        verify_candidates_visually(
            &agent,
            fp,
            &mut list,
            req.local_pages,
            req.local_lang,
            cancel,
        );
        sort_candidates_prefer_hanzi(&mut list, req.local_lang);
    }
    list.truncate(req.max_results.clamp(1, EH_GDATA_MAX_BATCH));
    Ok(list)
}

/// Interactive inline keyword re-search on E-Hentai from inside the candidate picker modal.
pub fn search_ehentai_by_keyword(
    keyword: &str,
    req: &super::NhentaiSearchRequest<'_>,
    cfg: &OnlineFetchConfig,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    let trimmed = keyword.trim();
    if trimmed.is_empty() {
        return Ok(Vec::new());
    }
    let agent = build_agent(cfg)?;
    let lookup = lookup_by_title_queries(&agent, &[trimmed], cfg.interval_preset, cancel, None)?;
    if lookup.pairs.is_empty() {
        return Ok(Vec::new());
    }
    let mut list = fetch_ehentai_gdata(&agent, &lookup.pairs, cfg.interval_preset, cancel)?;
    let norm_artists = normalize_artists(req.artists);
    let local_norm = canonical_title_norm(trimmed);
    let score_ctx = MatchContext {
        local_title_norm: &local_norm,
        local_pages: req.local_pages,
        local_artists: &norm_artists,
        local_lang: req.local_lang,
        hash_matched: false,
    };
    rerank_candidates(&mut list, &score_ctx, req.extra_titles);
    if let Some(fp) = req.local_cover
        && !list.iter().any(|c| c.confidence >= 88)
    {
        verify_candidates_visually(
            &agent,
            fp,
            &mut list,
            req.local_pages,
            req.local_lang,
            cancel,
        );
        sort_candidates_prefer_hanzi(&mut list, req.local_lang);
    }
    list.truncate(req.max_results.clamp(1, EH_GDATA_MAX_BATCH));
    Ok(list)
}

/// Lookup E-Hentai `(gid, token)` candidates for a book (SHA-1 hash first, then title search).
pub fn lookup_ehentai_links(
    title: &str,
    cover_sha1: &str,
    artists: &[String],
    cfg: &OnlineFetchConfig,
    cancel: Option<&AtomicBool>,
) -> Result<EhLinkLookup, MetadataError> {
    let agent = build_agent(cfg)?;
    lookup_ehentai_links_with_agent(
        &agent,
        title,
        cover_sha1,
        artists,
        cfg.interval_preset,
        cancel,
    )
}

/// Hydrate up to any number of `(gid, token)` pairs via `api.e-hentai.org/api.php` in chunks of 25.
pub fn fetch_ehentai_gdata_batch(
    gidlist: &[(u64, String)],
    cfg: &OnlineFetchConfig,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    let agent = build_agent(cfg)?;
    fetch_ehentai_gdata(&agent, gidlist, cfg.interval_preset, cancel)
}

pub(crate) fn lookup_ehentai_links_with_agent(
    agent: &ureq::Agent,
    title: &str,
    cover_sha1: &str,
    artists: &[String],
    preset: BatchIntervalPreset,
    cancel: Option<&AtomicBool>,
) -> Result<EhLinkLookup, MetadataError> {
    let mut last_err: Option<MetadataError> = None;

    if let Some(hit) = lookup_by_sha1(agent, cover_sha1, preset, cancel, &mut last_err)? {
        return Ok(hit);
    }

    let queries = build_smart_queries(title, artists);
    let eh_queries = select_ehentai_queries(&queries);
    lookup_by_title_queries(agent, &eh_queries, preset, cancel, last_err)
}

fn lookup_by_sha1(
    agent: &ureq::Agent,
    cover_sha1: &str,
    preset: BatchIntervalPreset,
    cancel: Option<&AtomicBool>,
    last_err: &mut Option<MetadataError>,
) -> Result<Option<EhLinkLookup>, MetadataError> {
    let sha1_clean = cover_sha1.trim();
    if sha1_clean.len() != 40 || !sha1_clean.chars().all(|c| c.is_ascii_hexdigit()) {
        return Ok(None);
    }
    let url = format!("https://e-hentai.org/?f_shash={sha1_clean}&fs_exp=on&f_sh=on");
    match get_ehentai_html(agent, &url, preset, cancel) {
        Ok(html) => {
            let pairs = parse_ehentai_links_from_html(&html, 10);
            if pairs.is_empty() {
                Ok(None)
            } else {
                Ok(Some(EhLinkLookup {
                    pairs,
                    hash_matched: true,
                }))
            }
        }
        Err(e @ MetadataError::Cancelled | e @ MetadataError::RateLimited(_)) => Err(e),
        Err(e) => {
            *last_err = Some(e);
            Ok(None)
        }
    }
}

fn select_ehentai_queries(queries: &[String]) -> Vec<&str> {
    let mut out = Vec::with_capacity(2);
    if queries.len() >= 2 {
        out.push(queries[1].as_str());
        out.push(queries[0].as_str());
    } else if let Some(first) = queries.first() {
        out.push(first.as_str());
    }
    if let Some(third) = queries.get(2)
        && out.len() < 2
    {
        out.push(third.as_str());
    }
    out
}

fn lookup_by_title_queries(
    agent: &ureq::Agent,
    eh_queries: &[&str],
    preset: BatchIntervalPreset,
    cancel: Option<&AtomicBool>,
    mut last_err: Option<MetadataError>,
) -> Result<EhLinkLookup, MetadataError> {
    let mut pairs: Vec<(u64, String)> = Vec::new();
    let mut seen_gids: HashSet<u64> = HashSet::new();

    for q in eh_queries {
        if is_cancelled(cancel) {
            return Err(MetadataError::Cancelled);
        }
        let encoded = percent_encode_query(q);
        let url = format!("https://e-hentai.org/?f_search={encoded}&f_sh=on&f_cats=0");
        match get_ehentai_html(agent, &url, preset, cancel) {
            Ok(html) => {
                last_err = None;
                for (gid, tok) in parse_ehentai_links_from_html(&html, 8) {
                    if seen_gids.insert(gid) {
                        pairs.push((gid, tok));
                    }
                }
                if !pairs.is_empty() {
                    break;
                }
            }
            Err(e @ MetadataError::Cancelled | e @ MetadataError::RateLimited(_)) => return Err(e),
            Err(e) => last_err = Some(e),
        }
    }

    if pairs.is_empty()
        && let Some(err) = last_err
    {
        return Err(err);
    }

    Ok(EhLinkLookup {
        pairs,
        hash_matched: false,
    })
}

pub(crate) fn fetch_ehentai_gdata(
    agent: &ureq::Agent,
    gidlist: &[(u64, String)],
    preset: BatchIntervalPreset,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    if gidlist.is_empty() {
        return Ok(Vec::new());
    }

    let mut all_meta = Vec::with_capacity(gidlist.len());
    for chunk in gidlist.chunks(EH_GDATA_MAX_BATCH) {
        let payload: Vec<serde_json::Value> = chunk
            .iter()
            .map(|(g, t)| serde_json::json!([g, t]))
            .collect();
        let req_body = serde_json::json!({
            "method": "gdata",
            "gidlist": payload,
            "namespace": 1
        })
        .to_string();

        let body = post_ehentai_gdata_body(agent, &req_body, preset, cancel)?;
        all_meta.extend(parse_ehentai_gdata_list_json(&body)?);
    }

    Ok(all_meta)
}

fn validate_custom_source_url(url: &str, has_api_key: bool) -> Result<(), MetadataError> {
    let low = url.trim().to_ascii_lowercase();
    let is_https = low.starts_with("https://");
    let is_loopback_http = low.starts_with("http://127.0.0.1")
        || low.starts_with("http://localhost")
        || low.starts_with("http://[::1]");
    let is_http = low.starts_with("http://");

    if !(is_https || is_http) {
        return Err(MetadataError::Http(
            "第三方來源網址必須以 https:// 或 http:// 開頭".to_string(),
        ));
    }
    if has_api_key && !is_https && !is_loopback_http {
        return Err(MetadataError::Http(
            "攜帶 API Key 的第三方來源必須使用 https://（或本機 localhost）以防金鑰明文外洩"
                .to_string(),
        ));
    }
    Ok(())
}

/// Query a user-configured third-party metadata source (URL template with `{query}` / `{sha1}`).
pub fn search_custom_source(
    source: &CustomMetadataSource,
    title: &str,
    cover_sha1: &str,
    local_pages: u32,
    artists: &[String],
    cfg: &OnlineFetchConfig,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    let query = build_smart_queries(title, artists)
        .into_iter()
        .next()
        .unwrap_or_else(|| title.trim().to_string());
    let encoded_q = percent_encode_query(&query);
    let encoded_sha1 = percent_encode_query(cover_sha1.trim());

    let url = if source.search_url_template.contains("{query}")
        || source.search_url_template.contains("{sha1}")
    {
        source
            .search_url_template
            .replace("{query}", &encoded_q)
            .replace("{sha1}", &encoded_sha1)
    } else if source.search_url_template.contains('?') {
        format!("{}&query={encoded_q}", source.search_url_template)
    } else {
        format!("{}?query={encoded_q}", source.search_url_template)
    };

    let clean_key: String = source
        .api_key
        .trim()
        .chars()
        .filter(|c| !c.is_ascii_control())
        .collect();
    validate_custom_source_url(&url, !clean_key.is_empty())?;

    let agent = build_agent(cfg)?;
    enforce_host_rate_limit(RateHost::Custom, cfg.interval_preset, None)?;

    let mut req = agent.get(&url).header("Accept", "application/json");
    if !clean_key.is_empty() {
        let header_val = format_auth_header(&clean_key);
        req = req
            .header("Authorization", &header_val)
            .header("X-API-Key", &clean_key);
    }

    let mut resp = req
        .call()
        .map_err(|e| MetadataError::Http(format!("第三方來源 [{}] 請求失敗: {e}", source.name)))?;
    let body = read_bounded_body(&mut resp, MAX_JSON_BODY_BYTES, "讀取第三方來源回應失敗")?;

    let mut list = parse_custom_source_json(&body, &source.name, CUSTOM_INTERACTIVE_MAX_RESULTS)?;
    let norm_artists = normalize_artists(artists);
    let local_norm = canonical_title_norm(title);
    let score_ctx = MatchContext {
        local_title_norm: &local_norm,
        local_pages,
        local_artists: &norm_artists,
        local_lang: "",
        hash_matched: false,
    };
    rerank_candidates(&mut list, &score_ctx, &[]);
    list.truncate(CUSTOM_INTERACTIVE_MAX_RESULTS);
    Ok(list)
}
