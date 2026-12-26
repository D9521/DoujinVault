//! Batched E-Hentai gdata window execution for degraded or EH-only batch runs.

use super::provider::BatchMetadataProvider;
use super::runner::{
    BatchRunEnv, BatchRunState, EHENTAI_ACCEPT_THRESHOLD, MAX_CONSECUTIVE_TOTAL_NET_ERRORS,
    StepControl, is_cancelled, persist_match,
};
use super::{BatchMode, BatchProgress, ResolvedBookQuery, resolve_book_search_profile};
use crate::db::{Database, UnmatchedBookRow};
use crate::error::MetadataError;
use crate::metadata::online_fetcher::{FetchedMetadata, is_config_fatal_error};
use crate::model::TagNamespace;
use std::collections::HashMap;

impl BatchRunState {
    pub(super) fn run_ehentai_window<P: BatchMetadataProvider, F: FnMut(&BatchProgress)>(
        &mut self,
        db: &mut Database,
        slice: &[UnmatchedBookRow],
        base_idx: usize,
        env: &BatchRunEnv<'_, P>,
        on_progress: &mut F,
    ) -> StepControl {
        let window: Vec<(UnmatchedBookRow, ResolvedBookQuery)> = slice
            .iter()
            .map(|b| (b.clone(), resolve_book_search_profile(b)))
            .collect();

        self.emit_progress(self.nh_disabled, base_idx + 1, on_progress);
        let summary_snapshot = self.summary.clone();
        let nh_disabled = self.nh_disabled;
        let mode = self.mode;
        let mut step_cb = |offset_1based: usize| {
            let prog = BatchProgress {
                processed: (base_idx + offset_1based).min(summary_snapshot.total),
                total: summary_snapshot.total,
                matched_nhentai: summary_snapshot.matched_nhentai,
                matched_ehentai: summary_snapshot.matched_ehentai,
                not_found: summary_snapshot.not_found,
                net_failed: summary_snapshot.net_failed,
                nhentai_degraded: nh_disabled && mode == BatchMode::SmartMultiSource,
                last_error: summary_snapshot.last_error.clone(),
            };
            on_progress(&prog);
        };
        let results = env
            .provider
            .search_ehentai_window(&window, env.cancel, &mut step_cb);

        for ((book, prof), res) in window.into_iter().zip(results) {
            if is_cancelled(env.cancel) {
                self.summary.cancelled = true;
                return StepControl::Stop;
            }
            if let StepControl::Stop =
                self.record_ehentai_window_item(db, &book, &prof, res, env.translation_dict)
            {
                return StepControl::Stop;
            }
            self.emit_progress(self.nh_disabled, self.summary.processed, on_progress);
        }
        StepControl::Continue
    }

    fn record_ehentai_window_item(
        &mut self,
        db: &mut Database,
        book: &UnmatchedBookRow,
        prof: &ResolvedBookQuery,
        res: Result<Vec<FetchedMetadata>, MetadataError>,
        translation_dict: Option<&HashMap<(TagNamespace, String), String>>,
    ) -> StepControl {
        let cands = match res {
            Ok(c) => c,
            Err(MetadataError::Cancelled) => {
                self.summary.cancelled = true;
                return StepControl::Stop;
            }
            Err(e) => {
                self.summary.processed += 1;
                return self.record_window_error(book.id, &e);
            }
        };

        self.summary.processed += 1;
        self.consecutive_total_net_errors = 0;
        let Some(meta) = cands
            .into_iter()
            .find(|m| m.confidence >= EHENTAI_ACCEPT_THRESHOLD)
        else {
            self.summary.not_found += 1;
            self.logger.log(&format!(
                "MISS[EH-batch] book={} title={:?}",
                book.id, prof.title
            ));
            return StepControl::Continue;
        };

        if let Err(e) = persist_match(db, book.id, meta, translation_dict) {
            self.summary.stop_error = Some(format!("寫入資料庫失敗：{e}"));
            self.logger
                .log(&format!("ERROR book={} db_write={e}", book.id));
            return StepControl::Stop;
        }
        self.summary.matched_ehentai += 1;
        self.logger.log(&format!(
            "MATCH[EH-batch] book={} title={:?}",
            book.id, prof.title
        ));
        StepControl::Continue
    }

    fn record_window_error(&mut self, book_id: i64, err: &MetadataError) -> StepControl {
        let msg = err.to_string();
        self.summary.last_error = Some(msg.clone());
        self.summary.net_failed += 1;
        self.logger
            .log(&format!("ERR[EH-batch] book={book_id} err={msg}"));
        if is_config_fatal_error(err) {
            self.summary.stop_error = Some(msg);
            return StepControl::Stop;
        }
        self.consecutive_total_net_errors += 1;
        if self.consecutive_total_net_errors >= MAX_CONSECUTIVE_TOTAL_NET_ERRORS {
            self.summary.stop_error = Some(format!("連續多次網路請求失敗，已自動暫停：{msg}"));
            return StepControl::Stop;
        }
        StepControl::Continue
    }
}
