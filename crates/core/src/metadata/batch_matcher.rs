//! Resilient multi-source online batch metadata matcher & `batch_match.log` writer.
//!
//! Designed for large local libraries (1,000+ books):
//! - Recovers intact titles & artists from `raw_filename` on-the-fly for existing `tier0`/`unmatched` rows.
//! - Degrades gracefully from nhentai v2 to E-Hentai (cover SHA-1 + title) on 401/403/429 or repeated
//!   nhentai failures instead of aborting the entire batch.
//! - Supports batched E-Hentai `gdata` hydration (up to 25 galleries per API POST) when running in
//!   E-Hentai-only or degraded mode.
//! - Persists structured diagnostics to `<data_dir>/batch_match.log`.

use crate::db::{Database, UnmatchedBookRow};
use crate::error::MetadataError;
use crate::metadata::filename_parser::{normalize_title, parse_doujin_filename};
use crate::metadata::online_fetcher::{
    ArtistAliasMap, EhLinkLookup, FetchedMetadata, MatchContext, OnlineFetchConfig,
    fetch_ehentai_gdata_batch, is_config_fatal_error, lookup_ehentai_links,
    score_candidate_detailed, search_ehentai_candidates_with_options,
    smart_search_nhentai_with_aliases,
};
use crate::model::{MetadataStatus, TagNamespace};
use std::collections::{HashMap, HashSet};
use std::fs::OpenOptions;
use std::io::Write as _;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant, SystemTime, UNIX_EPOCH};

const NHENTAI_ACCEPT_THRESHOLD: u8 = 55;
const EHENTAI_ACCEPT_THRESHOLD: u8 = 50;
const MAX_CONSECUTIVE_NH_ERRORS_BEFORE_DEGRADE: usize = 3;
const MAX_NH_RATE_LIMITS_BEFORE_DISABLE: usize = 3;
const NH_RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(60);
const MAX_CONSECUTIVE_TOTAL_NET_ERRORS: usize = 5;
const EH_GDATA_WINDOW_BOOKS: usize = 5;
const EH_GDATA_MAX_PAIRS: usize = 25;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum BatchMode {
    /// Try nhentai API v2 first, then fall back to E-Hentai cover SHA-1 + title search.
    /// Automatically degrades to E-Hentai-only if nhentai returns 401/403/429 (when enabled).
    SmartMultiSource,
    /// Query E-Hentai only (cover SHA-1 + title search with batched `gdata`).
    EHentaiOnly,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct BatchRunOptions {
    /// When true (default), SmartMultiSource automatically falls back to E-Hentai SHA-1/title
    /// search when nhentai misses or fails. When false, SmartMultiSource queries nhentai only.
    pub auto_fallback_ehentai: bool,
}

impl Default for BatchRunOptions {
    fn default() -> Self {
        Self {
            auto_fallback_ehentai: true,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct BatchProgress {
    pub processed: usize,
    pub total: usize,
    pub matched_nhentai: usize,
    pub matched_ehentai: usize,
    pub not_found: usize,
    pub net_failed: usize,
    pub nhentai_degraded: bool,
    pub last_error: Option<String>,
}

impl BatchProgress {
    pub fn matched_total(&self) -> usize {
        self.matched_nhentai + self.matched_ehentai
    }

    pub fn format_status_line(&self, mode: BatchMode) -> String {
        let mut s = match mode {
            BatchMode::SmartMultiSource => {
                let prefix = if self.nhentai_degraded {
                    "智能補全[僅EH]"
                } else {
                    "智能補全"
                };
                format!(
                    "{prefix} {}/{}：成功 {}（NH {} / EH {}）｜查無 {}",
                    self.processed,
                    self.total,
                    self.matched_total(),
                    self.matched_nhentai,
                    self.matched_ehentai,
                    self.not_found
                )
            }
            BatchMode::EHentaiOnly => format!(
                "E-Hentai 補全 {}/{}：成功 {}｜查無 {}",
                self.processed, self.total, self.matched_ehentai, self.not_found
            ),
        };
        if self.net_failed > 0 {
            s.push_str(&format!("｜失敗 {}", self.net_failed));
        }
        s
    }
}

#[derive(Debug, Clone, Default)]
pub struct BatchSummary {
    pub processed: usize,
    pub total: usize,
    pub matched_nhentai: usize,
    pub matched_ehentai: usize,
    pub not_found: usize,
    pub net_failed: usize,
    pub nh_disabled_reason: Option<String>,
    pub last_error: Option<String>,
    pub stop_error: Option<String>,
    pub cancelled: bool,
}

impl BatchSummary {
    pub fn matched_total(&self) -> usize {
        self.matched_nhentai + self.matched_ehentai
    }

    /// Concise summary suitable for the persistent library status banner and Toast.
    pub fn format_summary_line(&self, mode: BatchMode) -> String {
        let state = if self.stop_error.is_some() {
            "暫停"
        } else if self.cancelled {
            "已停止"
        } else {
            "完成"
        };
        let mut line = match mode {
            BatchMode::SmartMultiSource => format!(
                "智能補全{state}（{}/{}）：成功 {}（NH {} / EH {}）｜查無 {}｜失敗 {}",
                self.processed,
                self.total,
                self.matched_total(),
                self.matched_nhentai,
                self.matched_ehentai,
                self.not_found,
                self.net_failed
            ),
            BatchMode::EHentaiOnly => format!(
                "E-Hentai 補全{state}（{}/{}）：成功 {}｜查無 {}｜失敗 {}",
                self.processed, self.total, self.matched_ehentai, self.not_found, self.net_failed
            ),
        };
        if let Some(err) = self
            .stop_error
            .as_deref()
            .or(self.nh_disabled_reason.as_deref())
            .or(self.last_error.as_deref())
        {
            let short = truncate_chars(err, 80);
            line.push_str(&format!("｜{short}"));
        }
        line
    }

    pub fn has_warning_or_error(&self) -> bool {
        self.stop_error.is_some()
            || self.nh_disabled_reason.is_some()
            || self.net_failed > 0
            || self.cancelled
    }
}

/// Resolved search query profile for a local book (re-parsed from `raw_filename` when available).
#[derive(Debug, Clone)]
pub struct ResolvedBookQuery {
    pub title: String,
    pub title_norm: String,
    pub artists: Vec<String>,
    pub language_badge: String,
}

/// Recover clean title, artist/group list, and language badge from `raw_filename` if present,
/// fixing previously scanned rows whose titles were damaged by older bracket stripping.
pub fn resolve_book_search_profile(book: &UnmatchedBookRow) -> ResolvedBookQuery {
    let mut title = book.title.clone();
    let mut artists = book.artists.clone();
    let mut language_badge = book.language_badge.clone();

    if !book.raw_filename.trim().is_empty() {
        let parsed = parse_doujin_filename(&book.raw_filename);
        if !parsed.title.trim().is_empty() {
            title = parsed.title;
        }
        let mut seen: HashSet<String> = artists
            .iter()
            .map(|a| a.trim().to_ascii_lowercase())
            .collect();
        for a in parsed.artists.into_iter().chain(parsed.group) {
            let trimmed = a.trim().to_string();
            if !trimmed.is_empty() && seen.insert(trimmed.to_ascii_lowercase()) {
                artists.push(trimmed);
            }
        }
        if language_badge.is_empty() && !parsed.language_badge.is_empty() {
            language_badge = parsed.language_badge;
        }
    }

    let title_norm = normalize_title(&title);
    ResolvedBookQuery {
        title,
        title_norm,
        artists,
        language_badge,
    }
}

/// Abstraction over live network fetchers so batch degradation & fallback logic can be
/// exhaustively unit-tested offline without hitting real servers.
pub trait BatchMetadataProvider {
    fn search_nhentai(
        &self,
        title: &str,
        artists: &[String],
        local_pages: u32,
        local_lang: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<FetchedMetadata>, MetadataError>;

    fn search_ehentai(
        &self,
        title: &str,
        cover_sha1: &str,
        local_pages: u32,
        artists: &[String],
        local_lang: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<FetchedMetadata>, MetadataError>;

    /// Optional batch E-Hentai lookup optimization (collect links for a window of books and
    /// hydrate up to 25 galleries in a single `api.e-hentai.org/api.php` POST).
    fn supports_ehentai_gdata_batching(&self) -> bool {
        false
    }

    fn search_ehentai_window(
        &self,
        books: &[(UnmatchedBookRow, ResolvedBookQuery)],
        cancel: Option<&AtomicBool>,
        on_book_step: &mut dyn FnMut(usize),
    ) -> Vec<Result<Vec<FetchedMetadata>, MetadataError>> {
        books
            .iter()
            .enumerate()
            .map(|(offset, (book, prof))| {
                on_book_step(offset + 1);
                self.search_ehentai(
                    &prof.title,
                    &book.cover_sha1,
                    book.page_count,
                    &prof.artists,
                    &prof.language_badge,
                    cancel,
                )
            })
            .collect()
    }
}

pub struct LiveMetadataProvider<'a> {
    cfg: &'a OnlineFetchConfig,
    aliases: Option<ArtistAliasMap>,
}

impl<'a> LiveMetadataProvider<'a> {
    pub fn new(cfg: &'a OnlineFetchConfig) -> Self {
        Self { cfg, aliases: None }
    }

    pub fn with_aliases(cfg: &'a OnlineFetchConfig, aliases: ArtistAliasMap) -> Self {
        Self {
            cfg,
            aliases: Some(aliases),
        }
    }
}

impl BatchMetadataProvider for LiveMetadataProvider<'_> {
    fn search_nhentai(
        &self,
        title: &str,
        artists: &[String],
        local_pages: u32,
        local_lang: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<FetchedMetadata>, MetadataError> {
        smart_search_nhentai_with_aliases(
            title,
            artists,
            local_pages,
            local_lang,
            self.aliases.as_ref(),
            self.cfg,
            cancel,
            1, // Only hydrate top winning candidate in batch mode
        )
    }

    fn search_ehentai(
        &self,
        title: &str,
        cover_sha1: &str,
        local_pages: u32,
        artists: &[String],
        local_lang: &str,
        cancel: Option<&AtomicBool>,
    ) -> Result<Vec<FetchedMetadata>, MetadataError> {
        search_ehentai_candidates_with_options(
            title,
            cover_sha1,
            local_pages,
            artists,
            local_lang,
            self.cfg,
            cancel,
        )
    }

    fn supports_ehentai_gdata_batching(&self) -> bool {
        true
    }

    fn search_ehentai_window(
        &self,
        books: &[(UnmatchedBookRow, ResolvedBookQuery)],
        cancel: Option<&AtomicBool>,
        on_book_step: &mut dyn FnMut(usize),
    ) -> Vec<Result<Vec<FetchedMetadata>, MetadataError>> {
        // Phase 1: lookup `(gid, token)` links per book until we fill a 25-pair gdata batch.
        let mut per_book_links: Vec<Result<EhLinkLookup, MetadataError>> =
            Vec::with_capacity(books.len());
        let mut combined_pairs: Vec<(u64, String)> = Vec::new();
        let mut seen_gids: HashSet<u64> = HashSet::new();

        for (offset, (book, prof)) in books.iter().enumerate() {
            if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                per_book_links.push(Err(MetadataError::Cancelled));
                continue;
            }
            on_book_step(offset + 1);
            match lookup_ehentai_links(
                &prof.title,
                &book.cover_sha1,
                &prof.artists,
                self.cfg,
                cancel,
            ) {
                Ok(lookup) => {
                    for pair in &lookup.pairs {
                        if seen_gids.insert(pair.0) {
                            combined_pairs.push(pair.clone());
                        }
                    }
                    per_book_links.push(Ok(lookup));
                }
                Err(e) => per_book_links.push(Err(e)),
            }
        }

        if combined_pairs.is_empty() {
            return per_book_links
                .into_iter()
                .map(|r| r.map(|_| Vec::new()))
                .collect();
        }

        // Phase 2: hydrate all discovered links in batched 25-item `gdata` POST(s).
        let by_url: HashMap<String, FetchedMetadata> =
            match fetch_ehentai_gdata_batch(&combined_pairs, self.cfg, cancel) {
                Ok(list) => list
                    .into_iter()
                    .map(|m| (m.source_url.clone(), m))
                    .collect(),
                Err(e) => {
                    let msg = e.to_string();
                    return per_book_links
                        .into_iter()
                        .map(|r| match r {
                            Err(orig) => Err(orig),
                            Ok(lookup) if lookup.pairs.is_empty() => Ok(Vec::new()),
                            Ok(_) => Err(match &e {
                                MetadataError::Cancelled => MetadataError::Cancelled,
                                MetadataError::RateLimited(_) => {
                                    MetadataError::RateLimited(msg.clone())
                                }
                                _ => MetadataError::Http(msg.clone()),
                            }),
                        })
                        .collect();
                }
            };

        // Phase 3: score hydrated candidates for each book individually.
        books
            .iter()
            .zip(per_book_links)
            .map(|((book, prof), link_res)| {
                let lookup = link_res?;
                let ctx = MatchContext {
                    local_title_norm: &prof.title_norm,
                    local_pages: book.page_count,
                    local_artists: &prof.artists,
                    local_lang: &prof.language_badge,
                    hash_matched: lookup.hash_matched,
                };
                let mut cands: Vec<FetchedMetadata> = lookup
                    .pairs
                    .iter()
                    .filter_map(|(gid, tok)| {
                        let url = format!("https://e-hentai.org/g/{gid}/{tok}/");
                        by_url.get(&url).cloned()
                    })
                    .map(|mut m| {
                        m.confidence = score_candidate_detailed(&m, &ctx);
                        m
                    })
                    .collect();
                cands.sort_by_key(|a| std::cmp::Reverse(a.confidence));
                cands.truncate(3);
                Ok(cands)
            })
            .collect()
    }
}

struct BatchLogWriter {
    file: Option<std::fs::File>,
}

impl BatchLogWriter {
    fn open(log_path: Option<&Path>) -> Self {
        let file = log_path.and_then(|p| {
            if let Some(parent) = p.parent() {
                let _ = std::fs::create_dir_all(parent);
            }
            OpenOptions::new().create(true).append(true).open(p).ok()
        });
        Self { file }
    }

    fn log(&mut self, line: &str) {
        if let Some(ref mut f) = self.file {
            let ts = unix_now_secs();
            let _ = writeln!(f, "[{ts}] {line}");
            let _ = f.flush();
        }
    }
}

/// Read the most recent completed batch summary line from `batch_match.log`, if any.
pub fn read_last_summary_from_log(log_path: &Path) -> Option<String> {
    let content = std::fs::read_to_string(log_path).ok()?;
    for line in content.lines().rev() {
        if let Some(idx) = line.find("批量補全結束 |") {
            let tail = line[idx + "批量補全結束 |".len()..]
                .trim()
                .trim_end_matches("===")
                .trim();
            if !tail.is_empty() {
                return Some(tail.to_string());
            }
        }
    }
    None
}

/// Run resilient online batch matching over `books`, persisting matched metadata to `db`,
/// logging diagnostics to `log_path`, and invoking `on_progress` after each step.
#[allow(clippy::too_many_arguments)]
pub fn run_online_batch_match<P, F>(
    db: &mut Database,
    books: &[UnmatchedBookRow],
    mode: BatchMode,
    provider: &P,
    translation_dict: Option<&HashMap<(TagNamespace, String), String>>,
    cancel: Option<&AtomicBool>,
    log_path: Option<&Path>,
    on_progress: F,
) -> BatchSummary
where
    P: BatchMetadataProvider,
    F: FnMut(&BatchProgress),
{
    run_online_batch_match_with_options(
        db,
        books,
        mode,
        BatchRunOptions::default(),
        provider,
        translation_dict,
        cancel,
        log_path,
        on_progress,
    )
}

/// Run resilient online batch matching with explicit `BatchRunOptions` (e.g. controlling
/// whether nhentai misses/failures automatically fall back to E-Hentai SHA-1 search).
#[allow(clippy::too_many_arguments)]
pub fn run_online_batch_match_with_options<P, F>(
    db: &mut Database,
    books: &[UnmatchedBookRow],
    mode: BatchMode,
    options: BatchRunOptions,
    provider: &P,
    translation_dict: Option<&HashMap<(TagNamespace, String), String>>,
    cancel: Option<&AtomicBool>,
    log_path: Option<&Path>,
    mut on_progress: F,
) -> BatchSummary
where
    P: BatchMetadataProvider,
    F: FnMut(&BatchProgress),
{
    let mut logger = BatchLogWriter::open(log_path);
    let total = books.len();
    let allow_eh_fallback = mode == BatchMode::EHentaiOnly || options.auto_fallback_ehentai;
    logger.log(&format!(
        "=== 批量補全開始 | mode={mode:?} | auto_fallback_eh={allow_eh_fallback} | total={total} ==="
    ));

    let mut summary = BatchSummary {
        total,
        ..Default::default()
    };
    let mut nh_disabled = mode == BatchMode::EHentaiOnly;
    let mut nh_cooldown_until: Option<Instant> = None;
    let mut nh_rate_limit_hits = 0usize;
    let mut consecutive_nh_errors = 0usize;
    let mut consecutive_total_net_errors = 0usize;

    let mut idx = 0usize;
    while idx < books.len() {
        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            summary.cancelled = true;
            break;
        }

        // Auto-resume nhentai once its temporary 429 cooldown window expires
        if let Some(until) = nh_cooldown_until
            && Instant::now() >= until
        {
            nh_cooldown_until = None;
            logger.log("RESUME[NH] nhentai 429 冷卻結束，恢復使用 nhentai v2");
        }
        let nh_paused_now = nh_disabled || nh_cooldown_until.is_some();

        // When permanently running E-Hentai-only (not temporary cooldown) and provider supports batched gdata,
        // process a small window of books together to minimize `api.e-hentai.org/api.php` calls.
        if nh_disabled && allow_eh_fallback && provider.supports_ehentai_gdata_batching() {
            let end = (idx + EH_GDATA_WINDOW_BOOKS).min(books.len());
            let window: Vec<(UnmatchedBookRow, ResolvedBookQuery)> = books[idx..end]
                .iter()
                .map(|b| (b.clone(), resolve_book_search_profile(b)))
                .collect();

            emit_progress(&summary, nh_disabled, mode, idx + 1, &mut on_progress);
            let mut step_cb = |offset_1based: usize| {
                emit_progress(
                    &summary,
                    nh_disabled,
                    mode,
                    idx + offset_1based,
                    &mut on_progress,
                );
            };
            let results = provider.search_ehentai_window(&window, cancel, &mut step_cb);

            let mut should_break = false;
            for ((book, prof), res) in window.into_iter().zip(results) {
                if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
                    summary.cancelled = true;
                    should_break = true;
                    break;
                }
                summary.processed += 1;
                match res {
                    Ok(cands) => {
                        consecutive_total_net_errors = 0;
                        if let Some(meta) = cands
                            .into_iter()
                            .find(|m| m.confidence >= EHENTAI_ACCEPT_THRESHOLD)
                        {
                            if let Err(e) = persist_match(db, book.id, meta, translation_dict) {
                                summary.stop_error = Some(format!("寫入資料庫失敗：{e}"));
                                logger.log(&format!("ERROR book={} db_write={e}", book.id));
                                should_break = true;
                                break;
                            }
                            summary.matched_ehentai += 1;
                            logger.log(&format!(
                                "MATCH[EH-batch] book={} title={:?}",
                                book.id, prof.title
                            ));
                        } else {
                            summary.not_found += 1;
                            logger.log(&format!(
                                "MISS[EH-batch] book={} title={:?}",
                                book.id, prof.title
                            ));
                        }
                    }
                    Err(MetadataError::Cancelled) => {
                        summary.cancelled = true;
                        should_break = true;
                        break;
                    }
                    Err(e) => {
                        let msg = e.to_string();
                        summary.last_error = Some(msg.clone());
                        summary.net_failed += 1;
                        logger.log(&format!("ERR[EH-batch] book={} err={msg}", book.id));
                        if is_config_fatal_error(&e) {
                            summary.stop_error = Some(msg);
                            should_break = true;
                            break;
                        }
                        consecutive_total_net_errors += 1;
                        if consecutive_total_net_errors >= MAX_CONSECUTIVE_TOTAL_NET_ERRORS {
                            summary.stop_error =
                                Some(format!("連續多次網路請求失敗，已自動暫停：{msg}"));
                            should_break = true;
                            break;
                        }
                    }
                }
                emit_progress(
                    &summary,
                    nh_disabled,
                    mode,
                    summary.processed,
                    &mut on_progress,
                );
            }

            idx = end;
            if should_break {
                break;
            }
            continue;
        }

        // Standard SmartMultiSource per-book flow (nhentai v2 -> E-Hentai fallback)
        let book = &books[idx];
        let prof = resolve_book_search_profile(book);
        emit_progress(&summary, nh_paused_now, mode, idx + 1, &mut on_progress);

        let mut nh_err: Option<String> = None;
        let mut chosen: Option<(FetchedMetadata, bool)> = None; // (meta, is_nhentai)

        if !nh_paused_now {
            match provider.search_nhentai(
                &prof.title,
                &prof.artists,
                book.page_count,
                &prof.language_badge,
                cancel,
            ) {
                Ok(cands) => {
                    consecutive_nh_errors = 0;
                    if let Some(best) = cands
                        .into_iter()
                        .find(|c| c.confidence >= NHENTAI_ACCEPT_THRESHOLD)
                    {
                        chosen = Some((best, true));
                    }
                }
                Err(MetadataError::Cancelled) => {
                    summary.cancelled = true;
                    break;
                }
                Err(e) if is_config_fatal_error(&e) => {
                    let msg = e.to_string();
                    summary.last_error = Some(msg.clone());
                    summary.stop_error = Some(msg.clone());
                    logger.log(&format!("FATAL[config] book={} err={msg}", book.id));
                    break;
                }
                Err(MetadataError::AuthRejected(msg)) => {
                    if !allow_eh_fallback {
                        summary.last_error = Some(msg.clone());
                        summary.stop_error = Some(msg.clone());
                        logger.log(&format!("STOP[NH-auth,no-eh-fallback] book={} err={msg}", book.id));
                        break;
                    }
                    // 401/403: permanently degrade nhentai for this run and continue with E-Hentai.
                    nh_disabled = true;
                    let reason = format!("nhentai 已切換降級（僅用 E-Hentai）：{msg}");
                    summary.nh_disabled_reason = Some(reason.clone());
                    summary.last_error = Some(msg.clone());
                    nh_err = Some(msg);
                    logger.log(&format!("DEGRADE book={} {reason}", book.id));
                }
                Err(MetadataError::RateLimited(msg)) => {
                    // 429: temporarily cool down nhentai for 60s instead of disabling it forever!
                    nh_rate_limit_hits += 1;
                    summary.last_error = Some(msg.clone());
                    nh_err = Some(msg.clone());
                    if nh_rate_limit_hits >= MAX_NH_RATE_LIMITS_BEFORE_DISABLE {
                        if !allow_eh_fallback {
                            summary.stop_error = Some(format!(
                                "nhentai 多次觸發限流（429），已暫停（未啟用 E-Hentai 降級）：{msg}"
                            ));
                            logger.log(&format!("STOP[NH-429,no-eh-fallback] book={} err={msg}", book.id));
                            break;
                        }
                        nh_disabled = true;
                        let reason = format!(
                            "nhentai 多次觸發限流（429），已切換僅用 E-Hentai：{msg}"
                        );
                        summary.nh_disabled_reason = Some(reason.clone());
                        logger.log(&format!("DEGRADE book={} {reason}", book.id));
                    } else if allow_eh_fallback {
                        nh_cooldown_until = Some(Instant::now() + NH_RATE_LIMIT_COOLDOWN);
                        logger.log(&format!(
                            "COOLDOWN[NH] book={} hit={nh_rate_limit_hits} pause=60s err={msg}",
                            book.id
                        ));
                    }
                }
                Err(e) => {
                    let msg = e.to_string();
                    summary.last_error = Some(msg.clone());
                    nh_err = Some(msg.clone());
                    consecutive_nh_errors += 1;
                    logger.log(&format!(
                        "ERR[NH] book={} consecutive={consecutive_nh_errors} err={msg}",
                        book.id
                    ));
                    if consecutive_nh_errors >= MAX_CONSECUTIVE_NH_ERRORS_BEFORE_DEGRADE {
                        if !allow_eh_fallback {
                            summary.stop_error = Some(format!(
                                "nhentai 連續錯誤 {consecutive_nh_errors} 次，已暫停（未啟用 E-Hentai 降級）：{msg}"
                            ));
                            logger.log(&format!("STOP[NH-err,no-eh-fallback] book={} err={msg}", book.id));
                            break;
                        }
                        nh_disabled = true;
                        let reason = format!(
                            "nhentai 連續錯誤 {consecutive_nh_errors} 次，已自動切換僅用 E-Hentai：{msg}"
                        );
                        summary.nh_disabled_reason = Some(reason.clone());
                        logger.log(&format!("DEGRADE book={} {reason}", book.id));
                    }
                }
            }
        }

        let mut eh_err: Option<String> = None;
        if chosen.is_none()
            && allow_eh_fallback
            && !cancel.is_some_and(|c| c.load(Ordering::Acquire))
        {
            match provider.search_ehentai(
                &prof.title,
                &book.cover_sha1,
                book.page_count,
                &prof.artists,
                &prof.language_badge,
                cancel,
            ) {
                Ok(cands) => {
                    if let Some(best) = cands
                        .into_iter()
                        .find(|m| m.confidence >= EHENTAI_ACCEPT_THRESHOLD)
                    {
                        chosen = Some((best, false));
                    }
                }
                Err(MetadataError::Cancelled) => {
                    summary.cancelled = true;
                    break;
                }
                Err(e) if is_config_fatal_error(&e) => {
                    let msg = e.to_string();
                    summary.last_error = Some(msg.clone());
                    summary.stop_error = Some(msg.clone());
                    logger.log(&format!("FATAL[config] book={} err={msg}", book.id));
                    break;
                }
                Err(e) => {
                    let msg = e.to_string();
                    summary.last_error = Some(msg.clone());
                    eh_err = Some(msg.clone());
                    logger.log(&format!("ERR[EH] book={} err={msg}", book.id));
                }
            }
        }

        if cancel.is_some_and(|c| c.load(Ordering::Acquire)) {
            summary.cancelled = true;
            break;
        }

        summary.processed += 1;

        if let Some((meta, is_nhentai)) = chosen {
            consecutive_total_net_errors = 0;
            let src_label = if is_nhentai { "NH" } else { "EH" };
            let src_url = meta.source_url.clone();
            let conf = meta.confidence;
            if let Err(e) = persist_match(db, book.id, meta, translation_dict) {
                summary.stop_error = Some(format!("寫入資料庫失敗：{e}"));
                logger.log(&format!("ERROR book={} db_write={e}", book.id));
                break;
            }
            if is_nhentai {
                summary.matched_nhentai += 1;
            } else {
                summary.matched_ehentai += 1;
            }
            logger.log(&format!(
                "MATCH[{src_label}] book={} conf={conf} url={src_url} title={:?}",
                book.id, prof.title
            ));
        } else if let Some(err_msg) = eh_err {
            summary.net_failed += 1;
            consecutive_total_net_errors += 1;
            if consecutive_total_net_errors >= MAX_CONSECUTIVE_TOTAL_NET_ERRORS {
                summary.stop_error = Some(format!(
                    "連續 {consecutive_total_net_errors} 次網路請求失敗，已自動暫停：{err_msg}"
                ));
                logger.log(&format!("STOP consecutive_net_errors err={err_msg}"));
                break;
            }
        } else if !allow_eh_fallback && nh_err.is_some() {
            summary.net_failed += 1;
            consecutive_total_net_errors += 1;
            if consecutive_total_net_errors >= MAX_CONSECUTIVE_TOTAL_NET_ERRORS {
                let err_msg = nh_err.unwrap_or_default();
                summary.stop_error = Some(format!(
                    "連續 {consecutive_total_net_errors} 次網路請求失敗，已自動暫停：{err_msg}"
                ));
                logger.log(&format!("STOP consecutive_net_errors err={err_msg}"));
                break;
            }
        } else if nh_err.is_none() && !nh_paused_now {
            // Succeeded cleanly with HTTP 200 and returned no match.
            consecutive_total_net_errors = 0;
            let _ = db.mark_book_nh_not_found(book.id, true);
            summary.not_found += 1;
            let tag = if allow_eh_fallback { "both" } else { "NH-only" };
            logger.log(&format!("MISS[{tag}] book={} title={:?}", book.id, prof.title));
        } else {
            // E-Hentai checked cleanly and missed while nhentai was degraded/errored:
            // do NOT mark `nh_not_found = 1` so nhentai can still match this book later.
            consecutive_total_net_errors = 0;
            summary.not_found += 1;
            logger.log(&format!(
                "MISS[EH-only,kept-retryable] book={} title={:?}",
                book.id, prof.title
            ));
        }

        idx += 1;
    }

    logger.log(&format!(
        "=== 批量補全結束 | {} ===",
        summary.format_summary_line(mode)
    ));
    let _ = EH_GDATA_MAX_PAIRS;
    summary
}

fn emit_progress<F: FnMut(&BatchProgress)>(
    summary: &BatchSummary,
    nh_disabled: bool,
    mode: BatchMode,
    current_index: usize,
    on_progress: &mut F,
) {
    let prog = BatchProgress {
        processed: current_index.min(summary.total),
        total: summary.total,
        matched_nhentai: summary.matched_nhentai,
        matched_ehentai: summary.matched_ehentai,
        not_found: summary.not_found,
        net_failed: summary.net_failed,
        nhentai_degraded: nh_disabled && mode == BatchMode::SmartMultiSource,
        last_error: summary.last_error.clone(),
    };
    on_progress(&prog);
}

fn persist_match(
    db: &mut Database,
    book_id: i64,
    mut meta: FetchedMetadata,
    translation_dict: Option<&HashMap<(TagNamespace, String), String>>,
) -> Result<(), crate::error::DbError> {
    if let Some(dict) = translation_dict {
        for t in &mut meta.tags {
            if let Some(zh) = dict.get(&(t.namespace, t.name.clone())) {
                t.name_zh = Some(zh.clone());
            }
        }
    }
    let norm = normalize_title(&meta.title);
    let lang = (!meta.language_badge.is_empty()).then_some(meta.language_badge.as_str());
    db.apply_book_metadata(
        book_id,
        Some(&meta.title),
        Some(&meta.title_jp),
        Some(&norm),
        lang,
        Some(&meta.source_url),
        MetadataStatus::Tier2,
        &meta.tags,
        false,
    )
}

fn truncate_chars(s: &str, max_chars: usize) -> String {
    let mut iter = s.chars();
    let head: String = iter.by_ref().take(max_chars).collect();
    if iter.next().is_some() {
        format!("{head}…")
    } else {
        head
    }
}

fn unix_now_secs() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::db::NewBookRecord;
    use crate::model::{BookFormat, TagInput};
    use std::sync::atomic::AtomicUsize;

    struct FakeProvider {
        nh_mode: FakeNhBehavior,
        eh_hit_ids: HashSet<String>,
        nh_calls: AtomicUsize,
        eh_calls: AtomicUsize,
    }

    enum FakeNhBehavior {
        RateLimited429,
        Forbidden403,
        MatchTitles(HashSet<String>),
    }

    impl BatchMetadataProvider for FakeProvider {
        fn search_nhentai(
            &self,
            title: &str,
            _artists: &[String],
            local_pages: u32,
            _local_lang: &str,
            _cancel: Option<&AtomicBool>,
        ) -> Result<Vec<FetchedMetadata>, MetadataError> {
            self.nh_calls.fetch_add(1, Ordering::AcqRel);
            match &self.nh_mode {
                FakeNhBehavior::RateLimited429 => {
                    Err(MetadataError::RateLimited("nhentai HTTP 429".to_string()))
                }
                FakeNhBehavior::Forbidden403 => {
                    Err(MetadataError::AuthRejected("nhentai HTTP 403".to_string()))
                }
                FakeNhBehavior::MatchTitles(set) => {
                    if set.contains(title) {
                        Ok(vec![FetchedMetadata {
                            title: format!("NH {title}"),
                            title_jp: title.to_string(),
                            page_count: local_pages,
                            cover_url: String::new(),
                            source_url: "https://nhentai.net/g/621923/".to_string(),
                            source_name: "nhentai".to_string(),
                            language_badge: "中".to_string(),
                            confidence: 95,
                            tags: vec![TagInput::new(TagNamespace::Female, "sole female")],
                        }])
                    } else {
                        Ok(Vec::new())
                    }
                }
            }
        }

        fn search_ehentai(
            &self,
            title: &str,
            cover_sha1: &str,
            local_pages: u32,
            _artists: &[String],
            _local_lang: &str,
            _cancel: Option<&AtomicBool>,
        ) -> Result<Vec<FetchedMetadata>, MetadataError> {
            self.eh_calls.fetch_add(1, Ordering::AcqRel);
            if self.eh_hit_ids.contains(cover_sha1) {
                Ok(vec![FetchedMetadata {
                    title: format!("EH {title}"),
                    title_jp: title.to_string(),
                    page_count: local_pages,
                    cover_url: String::new(),
                    source_url: format!("https://e-hentai.org/g/123456/{}/", &cover_sha1[..10]),
                    source_name: "E-Hentai".to_string(),
                    language_badge: "中".to_string(),
                    confidence: 90,
                    tags: vec![TagInput::new(TagNamespace::Language, "chinese")],
                }])
            } else {
                Ok(Vec::new())
            }
        }
    }

    fn seed_test_books(db: &mut Database, count: usize) -> Vec<UnmatchedBookRow> {
        for i in 1..=count {
            let sha = format!("{i:040x}");
            db.upsert_book(&NewBookRecord {
                file_path: format!(r"C:\Books\book_{i}.cbz"),
                file_format: BookFormat::Cbz,
                file_size: 1024,
                mtime_secs: 100,
                raw_filename: format!("[Circle (Author{i})] 推しの【センシティブな】本{i} [DL版].cbz"),
                title: format!("推しの 本{i}"), // Intentionally old broken title in DB
                title_jp: String::new(),
                title_norm: format!("推しの本{i}"),
                page_count: 24,
                cover_sha1: sha,
                thumb_rel_path: String::new(),
                language_badge: String::new(),
                metadata_status: MetadataStatus::Tier0,
                source_url: String::new(),
                tags: Vec::new(),
            })
            .unwrap();
        }
        db.list_unmatched_books().unwrap()
    }

    #[test]
    fn degrades_from_nhentai_429_and_403_to_ehentai_without_aborting_batch() {
        for behavior in [FakeNhBehavior::RateLimited429, FakeNhBehavior::Forbidden403] {
            let mut db = Database::open_in_memory().unwrap();
            let books = seed_test_books(&mut db, 5);
            let mut eh_hits = HashSet::new();
            for b in &books[0..4] {
                eh_hits.insert(b.cover_sha1.clone());
            }

            let is_403 = matches!(behavior, FakeNhBehavior::Forbidden403);
            let provider = FakeProvider {
                nh_mode: behavior,
                eh_hit_ids: eh_hits,
                nh_calls: AtomicUsize::new(0),
                eh_calls: AtomicUsize::new(0),
            };
            let tmp = tempfile::tempdir().unwrap();
            let log_file = tmp.path().join("batch_match.log");

            let summary = run_online_batch_match(
                &mut db,
                &books,
                BatchMode::SmartMultiSource,
                &provider,
                None,
                None,
                Some(&log_file),
                |_| {},
            );

            assert!(
                summary.stop_error.is_none(),
                "batch must NOT abort on nhentai 429/403: {:?}",
                summary.stop_error
            );
            assert_eq!(summary.processed, 5, "all 5 books must be processed");
            assert_eq!(summary.matched_nhentai, 0);
            assert_eq!(summary.matched_ehentai, 4);
            assert_eq!(summary.not_found, 1);
            assert!(summary.last_error.is_some());
            assert_eq!(
                provider.nh_calls.load(Ordering::Acquire),
                1,
                "nhentai should only be called once before cooling down / degrading"
            );
            assert_eq!(provider.eh_calls.load(Ordering::Acquire), 5);

            // Book #5 missed on E-Hentai while nhentai was paused/degraded -> must NOT be locked as nh_not_found
            let b5 = db.get_book_detail(books[4].id).unwrap();
            assert!(!b5.nh_not_found);

            // Verify batch_match.log was written with summary details
            let log_text = std::fs::read_to_string(&log_file).unwrap();
            if is_403 {
                assert!(summary.nh_disabled_reason.is_some());
                assert!(log_text.contains("DEGRADE"));
            } else {
                assert!(log_text.contains("COOLDOWN[NH]"));
            }
            assert!(log_text.contains("MATCH[EH]"));
            assert!(log_text.contains("批量補全結束"));
        }
    }

    #[test]
    fn recovers_intact_inner_brackets_from_raw_filename_for_existing_db_rows() {
        let mut db = Database::open_in_memory().unwrap();
        let books = seed_test_books(&mut db, 2);
        let prof = resolve_book_search_profile(&books[0]);
        assert_eq!(prof.title, "推しの【センシティブな】本1");
        assert!(prof.artists.contains(&"Author1".to_string()));
        assert!(prof.artists.contains(&"Circle".to_string()));

        let mut nh_titles = HashSet::new();
        nh_titles.insert("推しの【センシティブな】本1".to_string());
        let provider = FakeProvider {
            nh_mode: FakeNhBehavior::MatchTitles(nh_titles),
            eh_hit_ids: HashSet::new(),
            nh_calls: AtomicUsize::new(0),
            eh_calls: AtomicUsize::new(0),
        };

        let summary = run_online_batch_match(
            &mut db,
            &books,
            BatchMode::SmartMultiSource,
            &provider,
            None,
            None,
            None,
            |_| {},
        );
        assert_eq!(summary.matched_nhentai, 1);
        assert_eq!(summary.not_found, 1);
        // Book #2 cleanly missed both nhentai and E-Hentai -> marked nh_not_found = true
        assert!(db.get_book_detail(books[1].id).unwrap().nh_not_found);
    }

    #[test]
    fn batch_honors_cancel_flag_and_supports_ehentai_window_batching() {
        let mut db = Database::open_in_memory().unwrap();
        let books = seed_test_books(&mut db, 6);
        let cancel = AtomicBool::new(true);
        let provider = FakeProvider {
            nh_mode: FakeNhBehavior::Forbidden403,
            eh_hit_ids: books.iter().map(|b| b.cover_sha1.clone()).collect(),
            nh_calls: AtomicUsize::new(0),
            eh_calls: AtomicUsize::new(0),
        };
        let cancelled_sum = run_online_batch_match(
            &mut db,
            &books,
            BatchMode::SmartMultiSource,
            &provider,
            None,
            Some(&cancel),
            None,
            |_| {},
        );
        assert!(cancelled_sum.cancelled);
        assert_eq!(cancelled_sum.processed, 0);
        assert!(cancelled_sum.stop_error.is_none());

        // Verify EHentaiOnly window batching processes all 6 books across 2 windows (5 + 1)
        struct WindowProvider {
            window_calls: AtomicUsize,
        }
        impl BatchMetadataProvider for WindowProvider {
            fn search_nhentai(
                &self,
                _title: &str,
                _artists: &[String],
                _local_pages: u32,
                _local_lang: &str,
                _cancel: Option<&AtomicBool>,
            ) -> Result<Vec<FetchedMetadata>, MetadataError> {
                unreachable!("EHentaiOnly mode must never call nhentai")
            }

            fn search_ehentai(
                &self,
                _title: &str,
                _cover_sha1: &str,
                _local_pages: u32,
                _artists: &[String],
                _local_lang: &str,
                _cancel: Option<&AtomicBool>,
            ) -> Result<Vec<FetchedMetadata>, MetadataError> {
                unreachable!("window batching should invoke search_ehentai_window")
            }

            fn supports_ehentai_gdata_batching(&self) -> bool {
                true
            }

            fn search_ehentai_window(
                &self,
                batch: &[(UnmatchedBookRow, ResolvedBookQuery)],
                _cancel: Option<&AtomicBool>,
                _on_book_step: &mut dyn FnMut(usize),
            ) -> Vec<Result<Vec<FetchedMetadata>, MetadataError>> {
                self.window_calls.fetch_add(1, Ordering::AcqRel);
                batch
                    .iter()
                    .map(|(b, p)| {
                        Ok(vec![FetchedMetadata {
                            title: format!("EH-Window {}", p.title),
                            title_jp: p.title.clone(),
                            page_count: b.page_count,
                            cover_url: String::new(),
                            source_url: format!("https://e-hentai.org/g/{}/a1b2c3d4e5/", b.id),
                            source_name: "E-Hentai".to_string(),
                            language_badge: "中".to_string(),
                            confidence: 92,
                            tags: Vec::new(),
                        }])
                    })
                    .collect()
            }
        }

        let wp = WindowProvider {
            window_calls: AtomicUsize::new(0),
        };
        let sum = run_online_batch_match(
            &mut db,
            &books,
            BatchMode::EHentaiOnly,
            &wp,
            None,
            None,
            None,
            |_| {},
        );
        assert_eq!(sum.processed, 6);
        assert_eq!(sum.matched_ehentai, 6);
        assert_eq!(wp.window_calls.load(Ordering::Acquire), 2);
        assert_eq!(
            sum.format_summary_line(BatchMode::EHentaiOnly),
            "E-Hentai 補全完成（6/6）：成功 6｜查無 0｜失敗 0"
        );
        assert!(!sum.has_warning_or_error());
    }

    #[test]
    fn reads_latest_summary_from_batch_log_and_persists_kv_settings() {
        let tmp = tempfile::tempdir().unwrap();
        let log_path = tmp.path().join("batch_match.log");
        std::fs::write(
            &log_path,
            "[100] === 批量補全開始 | mode=SmartMultiSource | total=10 ===\n\
             [110] === 批量補全結束 | 智能補全完成（10/10）：成功 8（NH 6 / EH 2）｜查無 2｜失敗 0 ===\n\
             [200] === 批量補全開始 | mode=EHentaiOnly | total=2 ===\n\
             [210] === 批量補全結束 | E-Hentai 補全完成（2/2）：成功 1｜查無 1｜失敗 0 ===\n",
        )
        .unwrap();

        let latest = read_last_summary_from_log(&log_path).unwrap();
        assert_eq!(latest, "E-Hentai 補全完成（2/2）：成功 1｜查無 1｜失敗 0");

        let mut db = Database::open_in_memory().unwrap();
        assert_eq!(db.load_kv_setting("last_batch_summary").unwrap(), None);
        db.save_kv_setting("last_batch_summary", &latest).unwrap();
        assert_eq!(
            db.load_kv_setting("last_batch_summary").unwrap().as_deref(),
            Some(latest.as_str())
        );
        db.save_kv_setting("last_batch_summary", "").unwrap();
        assert_eq!(
            db.load_kv_setting("last_batch_summary").unwrap().as_deref(),
            Some("")
        );

        // Verify Database::learn_artist_aliases learns 1-to-1 JP -> Romaji artist/group mappings
        db.upsert_book(&NewBookRecord {
            file_path: r"C:\Books\goma_matched.cbz".to_string(),
            file_format: BookFormat::Cbz,
            file_size: 2048,
            mtime_secs: 200,
            raw_filename: "[黒ごま製造工場 (ごまゴリラ)] 尻穴便女 堕 [中国翻訳].cbz".to_string(),
            title: "Shiriana Benjo da".to_string(),
            title_jp: "[黒ごま製造工場 (ごまゴリラ)] 尻穴便女 堕".to_string(),
            title_norm: "shirianabenjoda".to_string(),
            page_count: 55,
            cover_sha1: String::new(),
            thumb_rel_path: String::new(),
            language_badge: "中".to_string(),
            metadata_status: MetadataStatus::Tier2,
            source_url: "https://nhentai.net/g/539311/".to_string(),
            tags: vec![
                TagInput::new(TagNamespace::Artist, "goma gorilla"),
                TagInput::new(TagNamespace::Group, "kurogoma seizou koujou"),
            ],
        })
        .unwrap();
        let learned = db.learn_artist_aliases().unwrap();
        assert_eq!(
            learned.resolve_romaji_artists(&["ごまゴリラ".to_string()]),
            vec!["goma gorilla".to_string()]
        );
        assert_eq!(
            learned.resolve_romaji_groups(&["黒ごま製造工場".to_string()]),
            vec!["kurogoma seizou koujou".to_string()]
        );
    }

    #[test]
    fn disabling_auto_fallback_ehentai_skips_eh_and_pauses_on_nh_auth_failure() {
        use crate::model::BatchIntervalPreset;

        // Verify interval scaling presets
        assert_eq!(BatchIntervalPreset::Conservative.scale_millis(1500), 2250);
        assert_eq!(BatchIntervalPreset::Standard.scale_millis(1500), 1500);
        assert_eq!(BatchIntervalPreset::Fast.scale_millis(1500), 975);

        struct NoEhProvider {
            eh_called: AtomicBool,
            mode_auth_err: bool,
        }
        impl BatchMetadataProvider for NoEhProvider {
            fn search_nhentai(
                &self,
                _title: &str,
                _artists: &[String],
                _local_pages: u32,
                _local_lang: &str,
                _cancel: Option<&AtomicBool>,
            ) -> Result<Vec<FetchedMetadata>, MetadataError> {
                if self.mode_auth_err {
                    Err(MetadataError::AuthRejected("HTTP 401".to_string()))
                } else {
                    Ok(Vec::new())
                }
            }

            fn search_ehentai(
                &self,
                _title: &str,
                _cover_sha1: &str,
                _local_pages: u32,
                _artists: &[String],
                _local_lang: &str,
                _cancel: Option<&AtomicBool>,
            ) -> Result<Vec<FetchedMetadata>, MetadataError> {
                self.eh_called.store(true, Ordering::Release);
                Ok(Vec::new())
            }
        }

        let mut db = Database::open_in_memory().unwrap();
        let id = db
            .upsert_book(&NewBookRecord {
                file_path: r"C:\Books\no_eh_fallback.cbz".to_string(),
                file_format: BookFormat::Cbz,
                file_size: 1024,
                mtime_secs: 100,
                raw_filename: "Test Book.cbz".to_string(),
                title: "Test Book".to_string(),
                title_jp: String::new(),
                title_norm: "testbook".to_string(),
                page_count: 24,
                cover_sha1: "a".repeat(40),
                thumb_rel_path: String::new(),
                language_badge: "中".to_string(),
                metadata_status: MetadataStatus::Tier0,
                source_url: String::new(),
                tags: Vec::new(),
            })
            .unwrap();
        let books = db.list_unmatched_books().unwrap();

        // Case 1: nhentai misses cleanly -> E-Hentai must NOT be called, marked nh_not_found
        let p_miss = NoEhProvider {
            eh_called: AtomicBool::new(false),
            mode_auth_err: false,
        };
        let sum_miss = run_online_batch_match_with_options(
            &mut db,
            &books,
            BatchMode::SmartMultiSource,
            BatchRunOptions {
                auto_fallback_ehentai: false,
            },
            &p_miss,
            None,
            None,
            None,
            |_| {},
        );
        assert!(!p_miss.eh_called.load(Ordering::Acquire));
        assert_eq!(sum_miss.not_found, 1);
        assert!(db.get_book_detail(id).unwrap().nh_not_found);

        // Case 2: nhentai returns 401 -> stops with stop_error instead of degrading to E-Hentai
        db.mark_book_nh_not_found(id, false).unwrap();
        let books2 = db.list_unmatched_books().unwrap();
        let p_auth = NoEhProvider {
            eh_called: AtomicBool::new(false),
            mode_auth_err: true,
        };
        let sum_auth = run_online_batch_match_with_options(
            &mut db,
            &books2,
            BatchMode::SmartMultiSource,
            BatchRunOptions {
                auto_fallback_ehentai: false,
            },
            &p_auth,
            None,
            None,
            None,
            |_| {},
        );
        assert!(!p_auth.eh_called.load(Ordering::Acquire));
        assert!(sum_auth.stop_error.is_some());
    }
}
