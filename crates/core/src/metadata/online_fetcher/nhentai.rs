//! nhentai API v2 two-stage Recall -> Re-rank engine:
//! multi-route recall (primary + relaxed + structured artist/kana-romaji + pagination),
//! pool-IDF fuzzy re-ranking, perceptual cover verification, and top-K lazy hydration.

use super::http::{build_agent, get_nhentai_v2_json, is_cancelled};
use super::parsers::{parse_nhentai_gallery_json, parse_nhentai_search_page_json};
use super::query::{
    build_nhentai_structured_queries, build_pages_clause, build_recall_query_plan,
    extract_nhentai_id, percent_encode_query, sanitize_nhentai_text_query,
};
use super::rerank::{canonical_title_norm, rerank_candidates};
use super::scoring::{
    candidate_has_hanzi, is_exact_title_and_volume_match, score_candidate_detailed,
    sort_candidates_prefer_hanzi,
};
use super::visual::{CoverFingerprint, verify_candidates_visually};
use super::{ArtistAliasMap, FetchedMetadata, MatchContext, OnlineFetchConfig};
use crate::error::MetadataError;
use std::collections::HashSet;
use std::sync::atomic::AtomicBool;

const MAX_RECALL_POOL: usize = 48;
const INTERACTIVE_MAX_RESULTS: usize = 30;
const BATCH_MAX_RESULTS: usize = 3;
const BATCH_MAX_SEARCH_REQUESTS: usize = 7;
const INTERACTIVE_MAX_SEARCH_REQUESTS: usize = 11;

/// Parameter bundle for two-stage nhentai Recall -> Re-rank searches.
pub struct NhentaiSearchRequest<'a> {
    pub title: &'a str,
    pub extra_titles: &'a [String],
    pub artists: &'a [String],
    pub local_pages: u32,
    pub local_lang: &'a str,
    pub aliases: Option<&'a ArtistAliasMap>,
    pub local_cover: Option<&'a CoverFingerprint>,
    pub hydrate_limit: usize,
    pub max_results: usize,
}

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
    let max_results = if hydrate_limit >= 3 {
        INTERACTIVE_MAX_RESULTS
    } else {
        BATCH_MAX_RESULTS
    };
    let req = NhentaiSearchRequest {
        title,
        extra_titles: &[],
        artists,
        local_pages,
        local_lang,
        aliases,
        local_cover,
        hydrate_limit,
        max_results,
    };
    execute_nhentai_search(&agent, &req, cfg, cancel)
}

/// Single-book interactive nhentai search: retains up to 30 ranked candidates while
/// pre-hydrating only top 3 galleries (lazy hydration fetches full tags on demand for #4+).
pub fn search_nhentai_interactive(
    req: &NhentaiSearchRequest<'_>,
    cfg: &OnlineFetchConfig,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    let agent = build_agent(cfg)?;
    execute_nhentai_search(&agent, req, cfg, cancel)
}

/// Interactive inline keyword re-search from inside the candidate picker modal.
/// Queries nhentai directly with the user's edited keyword (pages 1..=2 when >25 results),
/// re-ranks against the keyword + book metadata, verifies covers visually, and pre-hydrates top 3.
pub fn search_nhentai_by_keyword(
    keyword: &str,
    req: &NhentaiSearchRequest<'_>,
    cfg: &OnlineFetchConfig,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    let q = sanitize_nhentai_text_query(keyword);
    if q.is_empty() {
        return Ok(Vec::new());
    }
    let agent = build_agent(cfg)?;
    let expanded_artists = expand_search_artists(req.artists, req.aliases);
    let local_norm = canonical_title_norm(&q);
    let local_norms = collect_local_norms(&local_norm, req.extra_titles);
    let score_ctx = MatchContext {
        local_title_norm: &local_norm,
        local_pages: req.local_pages,
        local_artists: &expanded_artists,
        local_lang: req.local_lang,
        hash_matched: false,
    };

    let mut acc = CandidateAccumulator::default();
    let encoded = percent_encode_query(&q);
    let total = fetch_nh_search_page(&agent, &encoded, 1, cfg, cancel, &score_ctx, &mut acc)?;
    if total > 25
        && !acc.has_confirmed_hit(&local_norms, &score_ctx)
        && acc.candidates.len() < MAX_RECALL_POOL
        && !is_cancelled(cancel)
    {
        fetch_optional_nh_page2(&agent, &encoded, cfg, cancel, &score_ctx, &mut acc)?;
    }

    finalize_nhentai_candidates(&agent, req, &score_ctx, &local_norms, cfg, cancel, acc)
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
    let req = NhentaiSearchRequest {
        title,
        extra_titles: &[],
        artists,
        local_pages,
        local_lang,
        aliases,
        local_cover,
        hydrate_limit,
        max_results: BATCH_MAX_RESULTS,
    };
    execute_nhentai_search(agent, &req, cfg, cancel)
}

fn execute_nhentai_search(
    agent: &ureq::Agent,
    req: &NhentaiSearchRequest<'_>,
    cfg: &OnlineFetchConfig,
    cancel: Option<&AtomicBool>,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    let query_plan = build_recall_query_plan(req.title, req.extra_titles, req.artists);
    let structured_queries =
        build_nhentai_structured_queries(req.artists, req.aliases, req.local_pages);
    if query_plan.primary.is_empty()
        && query_plan.relaxed.is_empty()
        && structured_queries.is_empty()
    {
        return Ok(Vec::new());
    }

    let local_norm = canonical_title_norm(req.title);
    let local_norms = collect_local_norms(&local_norm, req.extra_titles);
    let expanded_artists = expand_search_artists(req.artists, req.aliases);
    let score_ctx = MatchContext {
        local_title_norm: &local_norm,
        local_pages: req.local_pages,
        local_artists: &expanded_artists,
        local_lang: req.local_lang,
        hash_matched: false,
    };

    let mut acc = CandidateAccumulator::new(if req.max_results <= BATCH_MAX_RESULTS {
        BATCH_MAX_SEARCH_REQUESTS
    } else {
        INTERACTIVE_MAX_SEARCH_REQUESTS
    });
    let rctx = RecallCtx {
        agent,
        cfg,
        cancel,
        score_ctx: &score_ctx,
        local_norms: &local_norms,
    };
    // Reserve budget for structured artist+pages recall when primary/relaxed text queries miss.
    run_primary_recall(&rctx, &query_plan.primary, &mut acc)?;

    if !acc.has_confirmed_hit(&local_norms, &score_ctx) && acc.has_budget_for_relaxed() {
        run_relaxed_recall(&rctx, &query_plan.relaxed, &mut acc)?;
    }

    if !acc.has_confirmed_hit(&local_norms, &score_ctx) && acc.can_request() {
        run_structured_recall(&rctx, &structured_queries, &mut acc)?;
    }

    finalize_nhentai_candidates(agent, req, &score_ctx, &local_norms, cfg, cancel, acc)
}

fn finalize_nhentai_candidates(
    agent: &ureq::Agent,
    req: &NhentaiSearchRequest<'_>,
    score_ctx: &MatchContext<'_>,
    local_norms: &[String],
    cfg: &OnlineFetchConfig,
    cancel: Option<&AtomicBool>,
    mut acc: CandidateAccumulator,
) -> Result<Vec<FetchedMetadata>, MetadataError> {
    if acc.candidates.is_empty() {
        return Ok(Vec::new());
    }

    // Stage 2: Pool-wide local search-engine fuzzy re-ranking (N-gram + IDF + volume guards).
    rerank_candidates(&mut acc.candidates, score_ctx, req.extra_titles);

    // Stage 3: Perceptual cover visual verification on top 8 ranked candidates.
    let skip_visual = should_skip_visual_check(&acc.candidates, local_norms, score_ctx);
    if let Some(fp) = req.local_cover
        && !skip_visual
    {
        verify_candidates_visually(
            agent,
            fp,
            &mut acc.candidates,
            req.local_pages,
            req.local_lang,
            cancel,
        );
        sort_candidates_prefer_hanzi(&mut acc.candidates, req.local_lang);
    }

    let max_out = req.max_results.max(1);
    acc.candidates.truncate(max_out);

    // Stage 4: Pre-hydrate only top `hydrate_limit` candidates (3 for UI, 1 for batch).
    hydrate_top_candidates(
        agent,
        &mut acc.candidates,
        cfg,
        cancel,
        score_ctx,
        req.hydrate_limit,
    )?;

    sort_candidates_prefer_hanzi(&mut acc.candidates, req.local_lang);
    Ok(acc.candidates)
}

fn should_skip_visual_check(
    ranked: &[FetchedMetadata],
    local_norms: &[String],
    ctx: &MatchContext<'_>,
) -> bool {
    let Some(top) = ranked.first() else {
        return true;
    };
    let top_confirmed = top.confidence >= 96
        && is_exact_title_and_volume_match(top, local_norms)
        && candidate_has_hanzi(top)
        && (ctx.local_lang != "中" || top.language_badge == "中")
        && (ctx.local_pages == 0 || top.page_count == 0 || ctx.local_pages == top.page_count);
    if !top_confirmed {
        return false;
    }
    let has_close_competitor = ranked
        .get(1)
        .is_some_and(|second| top.confidence.saturating_sub(second.confidence) <= 6);
    !has_close_competitor
}

fn expand_search_artists(artists: &[String], aliases: Option<&ArtistAliasMap>) -> Vec<String> {
    match aliases {
        Some(map) => map.expand_artists(artists),
        None => ArtistAliasMap::default().expand_artists(artists),
    }
}

fn collect_local_norms(primary_norm: &str, extra_titles: &[String]) -> Vec<String> {
    let mut out = Vec::with_capacity(1 + extra_titles.len());
    if !primary_norm.is_empty() {
        out.push(primary_norm.to_string());
    }
    for extra in extra_titles {
        let norm = canonical_title_norm(extra);
        if !norm.is_empty() && !out.iter().any(|existing| existing == &norm) {
            out.push(norm);
        }
    }
    out
}

struct CandidateAccumulator {
    candidates: Vec<FetchedMetadata>,
    seen_urls: HashSet<String>,
    sent_queries: HashSet<String>,
    requests_sent: usize,
    max_requests: usize,
}

impl Default for CandidateAccumulator {
    fn default() -> Self {
        Self::new(INTERACTIVE_MAX_SEARCH_REQUESTS)
    }
}

impl CandidateAccumulator {
    fn new(max_requests: usize) -> Self {
        Self {
            candidates: Vec::new(),
            seen_urls: HashSet::new(),
            sent_queries: HashSet::new(),
            requests_sent: 0,
            max_requests: max_requests.max(1),
        }
    }

    fn can_request(&self) -> bool {
        self.requests_sent < self.max_requests && self.candidates.len() < MAX_RECALL_POOL
    }

    /// Leave at least 2 request slots for structured artist+pages queries so CJK-only titles
    /// that fail text tokenization always get their artist+pages recall turn.
    fn has_budget_for_relaxed(&self) -> bool {
        self.requests_sent.saturating_add(2) < self.max_requests
            && self.candidates.len() < MAX_RECALL_POOL
    }
    fn merge_batch(&mut self, batch: Vec<FetchedMetadata>, score_ctx: &MatchContext<'_>) {
        for mut item in batch {
            if self.candidates.len() >= MAX_RECALL_POOL {
                break;
            }
            if self.seen_urls.insert(item.source_url.clone()) {
                item.confidence = score_candidate_detailed(&item, score_ctx);
                self.candidates.push(item);
            }
        }
    }

    /// Strict early-exit guard: only stops recall early when a candidate has an exact
    /// title + volume alignment (or visual cover confirmation), close page count, Hanzi title,
    /// and matches Chinese preference when requested. Prevents premature exit on wrong volumes.
    fn has_confirmed_hit(&self, local_norms: &[String], score_ctx: &MatchContext<'_>) -> bool {
        self.candidates.iter().any(|cand| {
            let lang_ok = score_ctx.local_lang != "中" || cand.language_badge == "中";
            if !lang_ok || !candidate_has_hanzi(cand) {
                return false;
            }
            if cand.visual_verified {
                return true;
            }
            let pages_ok = score_ctx.local_pages == 0
                || cand.page_count == 0
                || score_ctx.local_pages.abs_diff(cand.page_count) <= 3;
            cand.confidence >= 88 && pages_ok && is_exact_title_and_volume_match(cand, local_norms)
        })
    }
}

struct RecallCtx<'a> {
    agent: &'a ureq::Agent,
    cfg: &'a OnlineFetchConfig,
    cancel: Option<&'a AtomicBool>,
    score_ctx: &'a MatchContext<'a>,
    local_norms: &'a [String],
}

fn run_primary_recall(
    rctx: &RecallCtx<'_>,
    primary_queries: &[String],
    acc: &mut CandidateAccumulator,
) -> Result<(), MetadataError> {
    let pages_clause = build_pages_clause(rctx.score_ctx.local_pages);
    let mut did_narrow_pages = false;

    for raw_q in primary_queries {
        if is_cancelled(rctx.cancel) {
            return Err(MetadataError::Cancelled);
        }
        if !acc.can_request() {
            break;
        }
        let q = sanitize_nhentai_text_query(raw_q);
        if q.is_empty() || !acc.sent_queries.insert(q.to_ascii_lowercase()) {
            continue;
        }
        let encoded = percent_encode_query(&q);
        let total = fetch_nh_search_page(
            rctx.agent,
            &encoded,
            1,
            rctx.cfg,
            rctx.cancel,
            rctx.score_ctx,
            acc,
        )?;
        if acc.has_confirmed_hit(rctx.local_norms, rctx.score_ctx) || !acc.can_request() {
            break;
        }

        if total > 25 && !is_cancelled(rctx.cancel) {
            narrow_or_paginate_broad_query(
                rctx,
                &q,
                &encoded,
                total,
                pages_clause.as_deref(),
                &mut did_narrow_pages,
                acc,
            )?;
            if acc.has_confirmed_hit(rctx.local_norms, rctx.score_ctx) || !acc.can_request() {
                break;
            }
        }
    }
    Ok(())
}

fn narrow_or_paginate_broad_query(
    rctx: &RecallCtx<'_>,
    q: &str,
    encoded: &str,
    total: usize,
    pages_clause: Option<&str>,
    did_narrow_pages: &mut bool,
    acc: &mut CandidateAccumulator,
) -> Result<(), MetadataError> {
    if !*did_narrow_pages && let Some(p_clause) = pages_clause {
        *did_narrow_pages = true;
        let narrowed = if rctx.score_ctx.local_lang == "中" || total > 60 {
            format!("{q} {p_clause} language:chinese")
        } else {
            format!("{q} {p_clause}")
        };
        if acc.sent_queries.insert(narrowed.to_ascii_lowercase()) {
            let enc_narrow = percent_encode_query(&narrowed);
            let _ = fetch_nh_search_page(
                rctx.agent,
                &enc_narrow,
                1,
                rctx.cfg,
                rctx.cancel,
                rctx.score_ctx,
                acc,
            )?;
            if acc.has_confirmed_hit(rctx.local_norms, rctx.score_ctx) {
                return Ok(());
            }
        }
        if acc.can_request() && (rctx.score_ctx.local_lang == "中" || total > 60) {
            let narrowed_all = format!("{q} {p_clause}");
            if acc.sent_queries.insert(narrowed_all.to_ascii_lowercase()) {
                let enc_all = percent_encode_query(&narrowed_all);
                let _ = fetch_nh_search_page(
                    rctx.agent,
                    &enc_all,
                    1,
                    rctx.cfg,
                    rctx.cancel,
                    rctx.score_ctx,
                    acc,
                )?;
                if acc.has_confirmed_hit(rctx.local_norms, rctx.score_ctx) {
                    return Ok(());
                }
            }
        }
    }

    // When a broad series query still lacks a confirmed hit (e.g. older volume 1 pushed to
    // page 2 by newer volumes), fetch page 2 so the true match enters the candidate pool.
    if acc.can_request() && !is_cancelled(rctx.cancel) {
        fetch_optional_nh_page2(
            rctx.agent,
            encoded,
            rctx.cfg,
            rctx.cancel,
            rctx.score_ctx,
            acc,
        )?;
    }
    Ok(())
}

fn run_relaxed_recall(
    rctx: &RecallCtx<'_>,
    relaxed_queries: &[String],
    acc: &mut CandidateAccumulator,
) -> Result<(), MetadataError> {
    for raw_q in relaxed_queries {
        if is_cancelled(rctx.cancel) {
            return Err(MetadataError::Cancelled);
        }
        if !acc.has_budget_for_relaxed() {
            break;
        }
        let q = sanitize_nhentai_text_query(raw_q);
        if q.is_empty() || !acc.sent_queries.insert(q.to_ascii_lowercase()) {
            continue;
        }
        let encoded = percent_encode_query(&q);
        let _ = fetch_nh_search_page(
            rctx.agent,
            &encoded,
            1,
            rctx.cfg,
            rctx.cancel,
            rctx.score_ctx,
            acc,
        )?;
        if acc.has_confirmed_hit(rctx.local_norms, rctx.score_ctx) {
            break;
        }
    }
    Ok(())
}

fn run_structured_recall(
    rctx: &RecallCtx<'_>,
    structured_queries: &[String],
    acc: &mut CandidateAccumulator,
) -> Result<(), MetadataError> {
    for sq in structured_queries {
        if is_cancelled(rctx.cancel) {
            return Err(MetadataError::Cancelled);
        }
        if !acc.can_request() {
            break;
        }
        if !acc.sent_queries.insert(sq.to_ascii_lowercase()) {
            continue;
        }
        let encoded = percent_encode_query(sq);
        let total = fetch_nh_search_page(
            rctx.agent,
            &encoded,
            1,
            rctx.cfg,
            rctx.cancel,
            rctx.score_ctx,
            acc,
        )?;
        if acc.has_confirmed_hit(rctx.local_norms, rctx.score_ctx) || !acc.can_request() {
            break;
        }
        if total > 25 && !is_cancelled(rctx.cancel) {
            if rctx.score_ctx.local_lang == "中" && total > 40 {
                let narrowed_zh = format!("{sq} language:chinese");
                if acc.sent_queries.insert(narrowed_zh.to_ascii_lowercase()) {
                    let enc_zh = percent_encode_query(&narrowed_zh);
                    let _ = fetch_nh_search_page(
                        rctx.agent,
                        &enc_zh,
                        1,
                        rctx.cfg,
                        rctx.cancel,
                        rctx.score_ctx,
                        acc,
                    )?;
                    if acc.has_confirmed_hit(rctx.local_norms, rctx.score_ctx) {
                        break;
                    }
                }
            } else if total <= 120 {
                fetch_optional_nh_page2(
                    rctx.agent,
                    &encoded,
                    rctx.cfg,
                    rctx.cancel,
                    rctx.score_ctx,
                    acc,
                )?;
                if acc.has_confirmed_hit(rctx.local_norms, rctx.score_ctx) {
                    break;
                }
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
    acc.requests_sent += 1;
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
        if !cand.tags.is_empty() || cand.confidence < 35 {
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
                    full.visual_verified = cand.visual_verified;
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
