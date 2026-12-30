//! nhentai API v2 multi-pass search, page-range narrowing, perceptual cover verification,
//! Hanzi title prioritization, and gallery hydration.

use super::http::{build_agent, get_nhentai_v2_json, is_cancelled};
use super::parsers::{parse_nhentai_gallery_json, parse_nhentai_search_page_json};
use super::query::{
    build_nhentai_structured_queries, build_pages_clause, build_smart_queries, extract_nhentai_id,
    percent_encode_query, sanitize_nhentai_text_query, split_and_clean_search_title,
};
use super::scoring::{candidate_has_hanzi, score_candidate_detailed, sort_candidates_prefer_hanzi};
use super::visual::{CoverFingerprint, verify_candidates_visually};
use super::{ArtistAliasMap, FetchedMetadata, MatchContext, OnlineFetchConfig};
use crate::error::MetadataError;
use crate::metadata::filename_parser::normalize_title;
use std::collections::HashSet;
use std::sync::atomic::AtomicBool;

/// Smart multi-pass search on nhentai API v2 with full page-1 candidate scoring and
/// `/api/v2/galleries/{id}` hydration for full tags.
pub fn smart_search_nhentai(
    title: &str,
    artists: &[String],
    local_pages: u32,
    cfg: &OnlineFetchConfig,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    smart_search_nhentai_with_options(title, artists, local_pages, "", cfg, None, 3)
}

/// Cancel-aware nhentai v2 search supporting custom language preference and hydration cap
/// (batch mode uses `hydrate_limit = 1` to halve API calls).
pub fn smart_search_nhentai_with_options(
    title: &str,
    artists: &[String],
    local_pages: u32,
    local_lang: &str,
    cfg: &OnlineFetchConfig,
    cancel: Option<&AtomicBool>,
    hydrate_limit: usize,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    smart_search_nhentai_with_aliases(
        title,
        artists,
        local_pages,
        local_lang,
        None,
        cfg,
        cancel,
        hydrate_limit,
    )
}

/// Full-featured nhentai v2 smart search with sanitized free-text, structured artist/group
/// + page-range fallback, and gallery hydration.
#[allow(clippy::too_many_arguments)]
pub fn smart_search_nhentai_with_aliases(
    title: &str,
    artists: &[String],
    local_pages: u32,
    local_lang: &str,
    aliases: Option<&ArtistAliasMap>,
    cfg: &OnlineFetchConfig,
    cancel: Option<&AtomicBool>,
    hydrate_limit: usize,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    smart_search_nhentai_with_cover(
        title,
        artists,
        local_pages,
        local_lang,
        aliases,
        None,
        cfg,
        cancel,
        hydrate_limit,
    )
}

/// Full-featured nhentai v2 smart search with optional perceptual cover verification ("以圖搜圖")
/// and Hanzi title prioritization.
#[allow(clippy::too_many_arguments)]
pub fn smart_search_nhentai_with_cover(
    title: &str,
    artists: &[String],
    local_pages: u32,
    local_lang: &str,
    aliases: Option<&ArtistAliasMap>,
    local_cover: Option<&CoverFingerprint>,
    cfg: &OnlineFetchConfig,
    cancel: Option<&AtomicBool>,
    hydrate_limit: usize,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    let agent = build_agent(cfg)?;
    smart_search_nhentai_with_agent(
        &agent,
        title,
        artists,
        local_pages,
        local_lang,
        aliases,
        local_cover,
        cfg,
        cancel,
        hydrate_limit,
    )
}

#[allow(clippy::too_many_arguments)]
pub(crate) fn smart_search_nhentai_with_agent(
    agent: &ureq::Agent,
    title: &str,
    artists: &[String],
    local_pages: u32,
    local_lang: &str,
    aliases: Option<&ArtistAliasMap>,
    local_cover: Option<&CoverFingerprint>,
    cfg: &OnlineFetchConfig,
    cancel: Option<&AtomicBool>,
    hydrate_limit: usize,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    let queries = build_smart_queries(title, artists);
    let structured_queries = build_nhentai_structured_queries(artists, aliases, local_pages);
    if queries.is_empty() && structured_queries.is_empty() {
        return Ok(Vec::new());
    }

    let local_norm = normalize_title(title);
    let expanded_artists = aliases
        .map(|m| m.expand_artists(artists))
        .unwrap_or_else(|| artists.to_vec());
    let score_ctx = MatchContext {
        local_title_norm: &local_norm,
        local_pages,
        local_artists: &expanded_artists,
        local_lang,
        hash_matched: false,
    };

    let mut acc = CandidateAccumulator::default();
    let phase1 = select_phase1_queries(title, queries);
    run_phase1_text_search(agent, &phase1, cfg, cancel, &score_ctx, &mut acc)?;

    if !acc.has_preferred_hit(74, local_lang) {
        run_phase2_structured_search(
            agent,
            &structured_queries,
            cfg,
            cancel,
            &score_ctx,
            &mut acc,
        )?;
    }

    // Perceptual visual cover verification: confirms matches when local title is translated,
    // messy, or Romaji-mismatched (e.g. Chinese filename vs Japanese/Romaji nhentai title).
    if let Some(fp) = local_cover
        && !acc.has_preferred_hit(82, local_lang)
        && !acc.candidates.is_empty()
    {
        verify_candidates_visually(
            agent,
            fp,
            &mut acc.candidates,
            local_pages,
            local_lang,
            cancel,
        );
    }

    sort_candidates_prefer_hanzi(&mut acc.candidates, local_lang);
    acc.candidates.truncate(3);

    hydrate_top_candidates(
        agent,
        &mut acc.candidates,
        cfg,
        cancel,
        &score_ctx,
        hydrate_limit,
    )?;

    sort_candidates_prefer_hanzi(&mut acc.candidates, local_lang);
    Ok(acc.candidates)
}

#[derive(Default)]
struct CandidateAccumulator {
    candidates: Vec<FetchedMetadata>,
    seen_urls: HashSet<String>,
    sent_queries: HashSet<String>,
}

impl CandidateAccumulator {
    fn merge_batch(&mut self, batch: Vec<FetchedMetadata>, score_ctx: &MatchContext<'_>) {
        for mut item in batch {
            if self.seen_urls.insert(item.source_url.clone()) {
                item.confidence = score_candidate_detailed(&item, score_ctx);
                self.candidates.push(item);
            }
        }
    }

    /// Returns true only when we already have a strong candidate that also carries a Hanzi
    /// title (and matches the preferred language if local language is explicitly Chinese).
    fn has_preferred_hit(&self, min_conf: u8, local_lang: &str) -> bool {
        self.candidates.iter().any(|c| {
            c.confidence >= min_conf
                && candidate_has_hanzi(c)
                && (local_lang != "中" || c.language_badge == "中")
        })
    }
}

fn select_phase1_queries(title: &str, queries: Vec<String>) -> Vec<String> {
    let (core_title, _) = split_and_clean_search_title(title);
    let mut phase1 = Vec::with_capacity(3);
    if core_title.chars().count() >= 5 && queries.len() >= 2 {
        phase1.push(queries[1].clone());
        for extra in queries.iter().skip(2).take(2) {
            phase1.push(extra.clone());
        }
        if phase1.len() < 2 {
            phase1.push(queries[0].clone());
        }
    } else {
        phase1.extend(queries.into_iter().take(3));
    }
    phase1
}

fn run_phase1_text_search(
    agent: &ureq::Agent,
    phase1_queries: &[String],
    cfg: &OnlineFetchConfig,
    cancel: Option<&AtomicBool>,
    score_ctx: &MatchContext<'_>,
    acc: &mut CandidateAccumulator,
) -> Result<(), MetadataError> {
    let pages_clause = build_pages_clause(score_ctx.local_pages);
    let mut did_narrow_pages = false;

    for raw_q in phase1_queries {
        if is_cancelled(cancel) {
            return Err(MetadataError::Cancelled);
        }
        let q = sanitize_nhentai_text_query(raw_q);
        if q.is_empty() || !acc.sent_queries.insert(q.to_ascii_lowercase()) {
            continue;
        }
        let encoded = percent_encode_query(&q);
        let total = fetch_nh_search_page(agent, &encoded, 1, cfg, cancel, score_ctx, acc)?;
        if acc.has_preferred_hit(78, score_ctx.local_lang) {
            break;
        }

        // When a broad series query returns >25 results (e.g. `彼女催眠` has 47 results across
        // volumes 1..4 so volume 1 falls onto page 2), narrow immediately by page count + language!
        if total > 25
            && !did_narrow_pages
            && let Some(ref p_clause) = pages_clause
            && !is_cancelled(cancel)
        {
            did_narrow_pages = true;
            let narrowed = if score_ctx.local_lang == "中" || total > 60 {
                format!("{q} {p_clause} language:chinese")
            } else {
                format!("{q} {p_clause}")
            };
            if acc.sent_queries.insert(narrowed.to_ascii_lowercase()) {
                let enc_narrow = percent_encode_query(&narrowed);
                let _ = fetch_nh_search_page(agent, &enc_narrow, 1, cfg, cancel, score_ctx, acc)?;
                if acc.has_preferred_hit(78, score_ctx.local_lang) {
                    break;
                }
            }
            if score_ctx.local_lang == "中" || total > 60 {
                let narrowed_all = format!("{q} {p_clause}");
                if acc.sent_queries.insert(narrowed_all.to_ascii_lowercase()) {
                    let enc_all = percent_encode_query(&narrowed_all);
                    let _ = fetch_nh_search_page(agent, &enc_all, 1, cfg, cancel, score_ctx, acc)?;
                    if acc.has_preferred_hit(78, score_ctx.local_lang) {
                        break;
                    }
                }
            }
        }
    }
    Ok(())
}

fn run_phase2_structured_search(
    agent: &ureq::Agent,
    structured_queries: &[String],
    cfg: &OnlineFetchConfig,
    cancel: Option<&AtomicBool>,
    score_ctx: &MatchContext<'_>,
    acc: &mut CandidateAccumulator,
) -> Result<(), MetadataError> {
    for sq in structured_queries {
        if is_cancelled(cancel) {
            return Err(MetadataError::Cancelled);
        }
        if !acc.sent_queries.insert(sq.to_ascii_lowercase()) {
            continue;
        }
        let encoded = percent_encode_query(sq);
        let total = fetch_nh_search_page(agent, &encoded, 1, cfg, cancel, score_ctx, acc)?;
        if acc.has_preferred_hit(78, score_ctx.local_lang) {
            break;
        }
        if (26..=100).contains(&total) && !is_cancelled(cancel) {
            fetch_optional_nh_page2(agent, &encoded, cfg, cancel, score_ctx, acc)?;
            if acc.has_preferred_hit(78, score_ctx.local_lang) {
                break;
            }
        }
    }
    Ok(())
}

fn fetch_nh_search_page(
    agent: &ureq::Agent,
    encoded_query: &str,
    page: usize,
    cfg: &OnlineFetchConfig,
    cancel: Option<&AtomicBool>,
    score_ctx: &MatchContext<'_>,
    acc: &mut CandidateAccumulator,
) -> Result<usize, MetadataError> {
    let url = format!("https://nhentai.net/api/v2/search?query={encoded_query}&page={page}");
    let body = get_nhentai_v2_json(
        agent,
        &url,
        cfg.nhentai_api_key.as_deref(),
        cfg.interval_preset,
        cancel,
    )?;
    let (batch, total) = parse_nhentai_search_page_json(&body, 25)?;
    acc.merge_batch(batch, score_ctx);
    Ok(total)
}

fn fetch_optional_nh_page2(
    agent: &ureq::Agent,
    encoded_query: &str,
    cfg: &OnlineFetchConfig,
    cancel: Option<&AtomicBool>,
    score_ctx: &MatchContext<'_>,
    acc: &mut CandidateAccumulator,
) -> Result<(), MetadataError> {
    match fetch_nh_search_page(agent, encoded_query, 2, cfg, cancel, score_ctx, acc) {
        Ok(_) => Ok(()),
        Err(
            e @ MetadataError::Cancelled
            | e @ MetadataError::AuthRejected(_)
            | e @ MetadataError::RateLimited(_),
        ) => Err(e),
        Err(_) => Ok(()),
    }
}

fn hydrate_top_candidates(
    agent: &ureq::Agent,
    candidates: &mut [FetchedMetadata],
    cfg: &OnlineFetchConfig,
    cancel: Option<&AtomicBool>,
    score_ctx: &MatchContext<'_>,
    hydrate_limit: usize,
) -> Result<(), MetadataError> {
    let mut hydrated = 0usize;
    for cand in candidates {
        if hydrated >= hydrate_limit {
            break;
        }
        if !cand.tags.is_empty() || cand.confidence < 45 {
            continue;
        }
        let Some(id_str) = extract_nhentai_id(&cand.source_url) else {
            continue;
        };
        if is_cancelled(cancel) {
            return Err(MetadataError::Cancelled);
        }
        let detail_url = format!("https://nhentai.net/api/v2/galleries/{id_str}");
        match get_nhentai_v2_json(
            agent,
            &detail_url,
            cfg.nhentai_api_key.as_deref(),
            cfg.interval_preset,
            cancel,
        ) {
            Ok(detail_body) => {
                if let Ok(mut full) = parse_nhentai_gallery_json(&detail_body) {
                    let rescored = score_candidate_detailed(&full, score_ctx);
                    full.confidence = rescored.max(cand.confidence);
                    *cand = full;
                }
            }
            Err(
                e @ MetadataError::Cancelled
                | e @ MetadataError::AuthRejected(_)
                | e @ MetadataError::RateLimited(_),
            ) => return Err(e),
            Err(_) => {}
        }
        hydrated += 1;
    }
    Ok(())
}
