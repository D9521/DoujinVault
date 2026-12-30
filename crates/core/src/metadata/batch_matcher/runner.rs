//! Resilient batch match state machine (nhentai v2 -> E-Hentai degradation & window batching).

use super::log_io::BatchLogWriter;
use super::provider::BatchMetadataProvider;
use super::{
    BatchMode, BatchProgress, BatchRunOptions, BatchSummary, ResolvedBookQuery,
    resolve_book_search_profile,
};
use crate::db::{Database, UnmatchedBookRow};
use crate::error::MetadataError;
use crate::metadata::apply_translation_dict;
use crate::metadata::filename_parser::normalize_title;
use crate::metadata::online_fetcher::{FetchedMetadata, is_config_fatal_error, sleep_cancelable};
use crate::model::{MetadataStatus, TagNamespace};
use std::collections::HashMap;
use std::path::Path;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

const NHENTAI_ACCEPT_THRESHOLD: u8 = 55;
pub(super) const EHENTAI_ACCEPT_THRESHOLD: u8 = 50;
const MAX_CONSECUTIVE_NH_ERRORS_BEFORE_DEGRADE: usize = 3;
const MAX_NH_RATE_LIMITS_BEFORE_DISABLE: usize = 3;
const NH_RATE_LIMIT_COOLDOWN: Duration = Duration::from_secs(60);
pub(super) const MAX_CONSECUTIVE_TOTAL_NET_ERRORS: usize = 5;
const EH_GDATA_WINDOW_BOOKS: usize = 5;

pub(super) enum StepControl {
    Continue,
    Stop,
}

pub(super) struct BatchRunEnv<'a, P> {
    pub(super) provider: &'a P,
    pub(super) translation_dict: Option<&'a HashMap<(TagNamespace, String), String>>,
    pub(super) cancel: Option<&'a AtomicBool>,
}

pub(super) struct BatchRunState {
    pub(super) mode: BatchMode,
    pub(super) allow_eh_fallback: bool,
    pub(super) summary: BatchSummary,
    pub(super) nh_disabled: bool,
    nh_cooldown_until: Option<Instant>,
    nh_rate_limit_hits: usize,
    consecutive_nh_errors: usize,
    pub(super) consecutive_total_net_errors: usize,
    pub(super) logger: BatchLogWriter,
}

impl BatchRunState {
    fn new(
        mode: BatchMode,
        options: BatchRunOptions,
        total: usize,
        log_path: Option<&Path>,
    ) -> Self {
        let allow_eh_fallback = mode == BatchMode::EHentaiOnly || options.auto_fallback_ehentai;
        let mut logger = BatchLogWriter::open(log_path);
        logger.log(&format!(
            "=== 批量補全開始 | mode={mode:?} | auto_fallback_eh={allow_eh_fallback} | total={total} ==="
        ));
        Self {
            mode,
            allow_eh_fallback,
            summary: BatchSummary {
                total,
                ..Default::default()
            },
            nh_disabled: mode == BatchMode::EHentaiOnly,
            nh_cooldown_until: None,
            nh_rate_limit_hits: 0,
            consecutive_nh_errors: 0,
            consecutive_total_net_errors: 0,
            logger,
        }
    }

    fn refresh_nh_cooldown(&mut self) {
        if let Some(until) = self.nh_cooldown_until
            && Instant::now() >= until
        {
            self.nh_cooldown_until = None;
            self.logger
                .log("RESUME[NH] nhentai 429 冷卻結束，恢復使用 nhentai v2");
        }
    }

    fn nh_paused_now(&self) -> bool {
        self.nh_disabled || self.nh_cooldown_until.is_some()
    }

    pub(super) fn emit_progress<F: FnMut(&BatchProgress)>(
        &self,
        nh_paused: bool,
        current_index: usize,
        cb: &mut F,
    ) {
        let prog = BatchProgress {
            processed: current_index.min(self.summary.total),
            total: self.summary.total,
            matched_nhentai: self.summary.matched_nhentai,
            matched_ehentai: self.summary.matched_ehentai,
            not_found: self.summary.not_found,
            net_failed: self.summary.net_failed,
            nhentai_degraded: nh_paused && self.mode == BatchMode::SmartMultiSource,
            last_error: self.summary.last_error.clone(),
        };
        cb(&prog);
    }

    fn run_single_book<P: BatchMetadataProvider, F: FnMut(&BatchProgress)>(
        &mut self,
        db: &mut Database,
        book: &UnmatchedBookRow,
        idx: usize,
        env: &BatchRunEnv<'_, P>,
        on_progress: &mut F,
    ) -> StepControl {
        let prof = resolve_book_search_profile(book);
        let nh_paused_now = self.nh_paused_now();
        self.emit_progress(nh_paused_now, idx + 1, on_progress);

        let mut nh_err: Option<String> = None;
        let mut chosen: Option<(FetchedMetadata, bool)> = None;

        if !nh_paused_now {
            match self.try_nhentai_book(book, &prof, env.provider, env.cancel, &mut nh_err) {
                Ok(hit) => chosen = hit,
                Err(StepControl::Stop) => return StepControl::Stop,
                Err(StepControl::Continue) => {}
            }
        }

        let mut eh_err: Option<String> = None;
        if chosen.is_none() && self.allow_eh_fallback && !is_cancelled(env.cancel) {
            match self.try_ehentai_book(book, &prof, env.provider, env.cancel, &mut eh_err) {
                Ok(hit) => chosen = hit,
                Err(StepControl::Stop) => return StepControl::Stop,
                Err(StepControl::Continue) => {}
            }
        }

        // Optional external visual reverse-image rescue (SauceNAO) when text + SHA-1 + local
        // cover verification still missed.
        if chosen.is_none() && !is_cancelled(env.cancel) {
            match env.provider.search_cover_rescue(book, &prof, env.cancel) {
                Ok(cands) => {
                    if let Some(best) = cands
                        .into_iter()
                        .find(|c| c.confidence >= NHENTAI_ACCEPT_THRESHOLD)
                    {
                        let is_nh = best.source_url.to_ascii_lowercase().contains("nhentai");
                        chosen = Some((best, is_nh));
                    }
                }
                Err(MetadataError::Cancelled) => {
                    self.summary.cancelled = true;
                    return StepControl::Stop;
                }
                Err(err) => {
                    self.logger
                        .log(&format!("WARN[SauceNAO] book={} err={err}", book.id));
                }
            }
        }

        if let Some((ref matched, _)) = chosen {
            env.provider
                .learn_aliases_from_match(&prof.artists, matched);
        }

        if is_cancelled(env.cancel) {
            self.summary.cancelled = true;
            return StepControl::Stop;
        }

        self.record_single_book_outcome(
            db,
            book,
            &prof,
            chosen,
            nh_err,
            eh_err,
            nh_paused_now,
            env.translation_dict,
        )
    }

    fn try_nhentai_book<P: BatchMetadataProvider>(
        &mut self,
        book: &UnmatchedBookRow,
        prof: &ResolvedBookQuery,
        provider: &P,
        cancel: Option<&AtomicBool>,
        nh_err: &mut Option<String>,
    ) -> Result<Option<(FetchedMetadata, bool)>, StepControl> {
        match provider.search_nhentai_for_book(book, prof, book.page_count, cancel) {
            Ok(cands) => {
                self.consecutive_nh_errors = 0;
                let hit = cands
                    .into_iter()
                    .find(|c| c.confidence >= NHENTAI_ACCEPT_THRESHOLD)
                    .map(|best| (best, true));
                Ok(hit)
            }
            Err(err) => {
                let ctrl = self.handle_nhentai_error(book.id, err, cancel, nh_err);
                Err(ctrl)
            }
        }
    }

    fn handle_nhentai_error(
        &mut self,
        book_id: i64,
        err: MetadataError,
        cancel: Option<&AtomicBool>,
        nh_err: &mut Option<String>,
    ) -> StepControl {
        match err {
            MetadataError::Cancelled => {
                self.summary.cancelled = true;
                StepControl::Stop
            }
            e if is_config_fatal_error(&e) => {
                let msg = e.to_string();
                self.summary.last_error = Some(msg.clone());
                self.summary.stop_error = Some(msg.clone());
                self.logger
                    .log(&format!("FATAL[config] book={book_id} err={msg}"));
                StepControl::Stop
            }
            MetadataError::AuthRejected(msg) => self.handle_nh_auth_rejected(book_id, msg, nh_err),
            MetadataError::RateLimited(msg) => {
                self.handle_nh_rate_limited(book_id, msg, cancel, nh_err)
            }
            e => self.handle_nh_generic_error(book_id, e.to_string(), nh_err),
        }
    }

    fn handle_nh_auth_rejected(
        &mut self,
        book_id: i64,
        msg: String,
        nh_err: &mut Option<String>,
    ) -> StepControl {
        if !self.allow_eh_fallback {
            self.summary.last_error = Some(msg.clone());
            self.summary.stop_error = Some(msg.clone());
            self.logger.log(&format!(
                "STOP[NH-auth,no-eh-fallback] book={book_id} err={msg}"
            ));
            return StepControl::Stop;
        }
        self.nh_disabled = true;
        let reason = format!("nhentai 已切換降級（僅用 E-Hentai）：{msg}");
        self.summary.nh_disabled_reason = Some(reason.clone());
        self.summary.last_error = Some(msg.clone());
        *nh_err = Some(msg);
        self.logger.log(&format!("DEGRADE book={book_id} {reason}"));
        StepControl::Continue
    }

    fn handle_nh_rate_limited(
        &mut self,
        book_id: i64,
        msg: String,
        cancel: Option<&AtomicBool>,
        nh_err: &mut Option<String>,
    ) -> StepControl {
        self.nh_rate_limit_hits += 1;
        self.summary.last_error = Some(msg.clone());
        *nh_err = Some(msg.clone());

        if self.nh_rate_limit_hits >= MAX_NH_RATE_LIMITS_BEFORE_DISABLE {
            if !self.allow_eh_fallback {
                self.summary.stop_error = Some(format!(
                    "nhentai 多次觸發限流（429），已暫停（未啟用 E-Hentai 降級）：{msg}"
                ));
                self.logger.log(&format!(
                    "STOP[NH-429,no-eh-fallback] book={book_id} err={msg}"
                ));
                return StepControl::Stop;
            }
            self.nh_disabled = true;
            let reason = format!("nhentai 多次觸發限流（429），已切換僅用 E-Hentai：{msg}");
            self.summary.nh_disabled_reason = Some(reason.clone());
            self.logger.log(&format!("DEGRADE book={book_id} {reason}"));
            return StepControl::Continue;
        }

        if self.allow_eh_fallback {
            self.nh_cooldown_until = Some(Instant::now() + NH_RATE_LIMIT_COOLDOWN);
            self.logger.log(&format!(
                "COOLDOWN[NH] book={book_id} hit={} pause=60s err={msg}",
                self.nh_rate_limit_hits
            ));
        } else {
            self.logger.log(&format!(
                "COOLDOWN[NH,no-eh-fallback] book={book_id} hit={} sleep=60s err={msg}",
                self.nh_rate_limit_hits
            ));
            if !sleep_cancelable(NH_RATE_LIMIT_COOLDOWN, cancel) {
                self.summary.cancelled = true;
                return StepControl::Stop;
            }
        }
        StepControl::Continue
    }

    fn handle_nh_generic_error(
        &mut self,
        book_id: i64,
        msg: String,
        nh_err: &mut Option<String>,
    ) -> StepControl {
        self.summary.last_error = Some(msg.clone());
        *nh_err = Some(msg.clone());
        self.consecutive_nh_errors += 1;
        self.logger.log(&format!(
            "ERR[NH] book={book_id} consecutive={} err={msg}",
            self.consecutive_nh_errors
        ));
        if self.consecutive_nh_errors < MAX_CONSECUTIVE_NH_ERRORS_BEFORE_DEGRADE {
            return StepControl::Continue;
        }
        if !self.allow_eh_fallback {
            self.summary.stop_error = Some(format!(
                "nhentai 連續錯誤 {} 次，已暫停（未啟用 E-Hentai 降級）：{msg}",
                self.consecutive_nh_errors
            ));
            self.logger.log(&format!(
                "STOP[NH-err,no-eh-fallback] book={book_id} err={msg}"
            ));
            return StepControl::Stop;
        }
        self.nh_disabled = true;
        let reason = format!(
            "nhentai 連續錯誤 {} 次，已自動切換僅用 E-Hentai：{msg}",
            self.consecutive_nh_errors
        );
        self.summary.nh_disabled_reason = Some(reason.clone());
        self.logger.log(&format!("DEGRADE book={book_id} {reason}"));
        StepControl::Continue
    }

    fn try_ehentai_book<P: BatchMetadataProvider>(
        &mut self,
        book: &UnmatchedBookRow,
        prof: &ResolvedBookQuery,
        provider: &P,
        cancel: Option<&AtomicBool>,
        eh_err: &mut Option<String>,
    ) -> Result<Option<(FetchedMetadata, bool)>, StepControl> {
        match provider.search_ehentai_for_book(book, prof, cancel) {
            Ok(cands) => {
                let hit = cands
                    .into_iter()
                    .find(|m| m.confidence >= EHENTAI_ACCEPT_THRESHOLD)
                    .map(|best| (best, false));
                Ok(hit)
            }
            Err(MetadataError::Cancelled) => {
                self.summary.cancelled = true;
                Err(StepControl::Stop)
            }
            Err(e) if is_config_fatal_error(&e) => {
                let msg = e.to_string();
                self.summary.last_error = Some(msg.clone());
                self.summary.stop_error = Some(msg.clone());
                self.logger
                    .log(&format!("FATAL[config] book={} err={msg}", book.id));
                Err(StepControl::Stop)
            }
            Err(e) => {
                let msg = e.to_string();
                self.summary.last_error = Some(msg.clone());
                *eh_err = Some(msg.clone());
                self.logger
                    .log(&format!("ERR[EH] book={} err={msg}", book.id));
                Err(StepControl::Continue)
            }
        }
    }

    #[allow(clippy::too_many_arguments)]
    fn record_single_book_outcome(
        &mut self,
        db: &mut Database,
        book: &UnmatchedBookRow,
        prof: &ResolvedBookQuery,
        chosen: Option<(FetchedMetadata, bool)>,
        nh_err: Option<String>,
        eh_err: Option<String>,
        nh_paused_now: bool,
        translation_dict: Option<&HashMap<(TagNamespace, String), String>>,
    ) -> StepControl {
        self.summary.processed += 1;

        if let Some((meta, is_nhentai)) = chosen {
            return self.record_matched_book(
                db,
                book.id,
                &prof.title,
                meta,
                is_nhentai,
                translation_dict,
            );
        }
        if let Some(err_msg) = eh_err {
            return self.record_consecutive_net_failure(&err_msg);
        }
        if !self.allow_eh_fallback
            && let Some(err_msg) = nh_err
        {
            return self.record_consecutive_net_failure(&err_msg);
        }

        self.consecutive_total_net_errors = 0;
        self.summary.not_found += 1;
        if nh_err.is_none() && !nh_paused_now {
            if let Err(e) = db.mark_book_nh_not_found(book.id, true) {
                self.logger
                    .log(&format!("WARN book={} mark_nh_not_found={e}", book.id));
            }
            let tag = if self.allow_eh_fallback {
                "both"
            } else {
                "NH-only"
            };
            self.logger.log(&format!(
                "MISS[{tag}] book={} title={:?}",
                book.id, prof.title
            ));
        } else {
            self.logger.log(&format!(
                "MISS[EH-only,kept-retryable] book={} title={:?}",
                book.id, prof.title
            ));
        }
        StepControl::Continue
    }

    fn record_matched_book(
        &mut self,
        db: &mut Database,
        book_id: i64,
        title: &str,
        meta: FetchedMetadata,
        is_nhentai: bool,
        translation_dict: Option<&HashMap<(TagNamespace, String), String>>,
    ) -> StepControl {
        self.consecutive_total_net_errors = 0;
        let src_label = if is_nhentai { "NH" } else { "EH" };
        let src_url = meta.source_url.clone();
        let conf = meta.confidence;
        if let Err(e) = persist_match(db, book_id, meta, translation_dict) {
            self.summary.stop_error = Some(format!("寫入資料庫失敗：{e}"));
            self.logger
                .log(&format!("ERROR book={book_id} db_write={e}"));
            return StepControl::Stop;
        }
        if is_nhentai {
            self.summary.matched_nhentai += 1;
        } else {
            self.summary.matched_ehentai += 1;
        }
        self.logger.log(&format!(
            "MATCH[{src_label}] book={book_id} conf={conf} url={src_url} title={title:?}"
        ));
        StepControl::Continue
    }

    fn record_consecutive_net_failure(&mut self, err_msg: &str) -> StepControl {
        self.summary.net_failed += 1;
        self.consecutive_total_net_errors += 1;
        if self.consecutive_total_net_errors >= MAX_CONSECUTIVE_TOTAL_NET_ERRORS {
            self.summary.stop_error = Some(format!(
                "連續 {} 次網路請求失敗，已自動暫停：{err_msg}",
                self.consecutive_total_net_errors
            ));
            self.logger
                .log(&format!("STOP consecutive_net_errors err={err_msg}"));
            return StepControl::Stop;
        }
        StepControl::Continue
    }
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

/// Run resilient online batch matching with explicit `BatchRunOptions`.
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
    let mut state = BatchRunState::new(mode, options, books.len(), log_path);
    let env = BatchRunEnv {
        provider,
        translation_dict,
        cancel,
    };

    let mut idx = 0usize;
    while idx < books.len() {
        if is_cancelled(cancel) {
            state.summary.cancelled = true;
            break;
        }
        state.refresh_nh_cooldown();

        if state.nh_disabled
            && state.allow_eh_fallback
            && provider.supports_ehentai_gdata_batching()
        {
            let end = (idx + EH_GDATA_WINDOW_BOOKS).min(books.len());
            let ctrl = state.run_ehentai_window(db, &books[idx..end], idx, &env, &mut on_progress);
            idx = end;
            if matches!(ctrl, StepControl::Stop) {
                break;
            }
            continue;
        }

        let ctrl = state.run_single_book(db, &books[idx], idx, &env, &mut on_progress);
        if matches!(ctrl, StepControl::Stop) {
            break;
        }
        idx += 1;
    }

    state.logger.log(&format!(
        "=== 批量補全結束 | {} ===",
        state.summary.format_summary_line(mode)
    ));
    state.logger.flush();
    state.summary
}

pub(super) fn is_cancelled(cancel: Option<&AtomicBool>) -> bool {
    cancel.is_some_and(|c| c.load(Ordering::Acquire))
}

pub(super) fn persist_match(
    db: &mut Database,
    book_id: i64,
    mut meta: FetchedMetadata,
    translation_dict: Option<&HashMap<(TagNamespace, String), String>>,
) -> Result<(), crate::error::DbError> {
    if let Some(dict) = translation_dict {
        apply_translation_dict(&mut meta.tags, dict);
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
