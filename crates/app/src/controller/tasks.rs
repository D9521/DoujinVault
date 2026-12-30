//! Background scan and online batch metadata matching tasks + persistent status banner.

use super::{
    AppController, LAST_BATCH_KIND_KEY, LAST_BATCH_SUMMARY_KEY, PROGRESS_THROTTLE_MS,
    format_panic_payload, with_controller,
};
use crate::win_platform;
use doujinvault_core::db::{Database, UnmatchedBookRow};
use doujinvault_core::metadata::batch_matcher::{
    BatchMode, BatchRunOptions, LiveMetadataProvider, read_last_summary_from_log,
    run_online_batch_match_with_options,
};
use doujinvault_core::scanner::{ScanProgress, scan_library_roots_with_quality};
use std::path::PathBuf;
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

impl AppController {
    pub(super) fn start_background_scan(&mut self) {
        if self.is_scanning {
            return;
        }
        let roots: Vec<PathBuf> = match self.db.list_library_roots() {
            Ok(list) if !list.is_empty() => {
                list.into_iter().map(|r| PathBuf::from(r.path)).collect()
            }
            _ => {
                self.show_toast("請先在「設定」中新增至少一個書庫資料夾");
                return;
            }
        };

        let cancel = Arc::new(AtomicBool::new(false));
        self.is_scanning = true;
        self.scan_cancel = Some(Arc::clone(&cancel));
        if let Some(win) = self.win.upgrade() {
            win.set_is_scanning(true);
            win.set_scan_status_text("正在掃描書庫...".into());
        }

        let db_path = self.db_path.clone();
        let thumbs_dir = self.thumbs_dir.clone();
        let dict = self.translation_dict.clone();
        let thumb_preset = self.settings.thumb_quality;

        let spawn_res = std::thread::Builder::new()
            .name("dv-scanner".to_string())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    let (prog_tx, prog_rx) = crossbeam_channel::bounded::<ScanProgress>(32);
                    let prog_relay = std::thread::spawn(move || {
                        let min_gap = Duration::from_millis(PROGRESS_THROTTLE_MS);
                        let mut last_push: Option<Instant> = None;
                        for p in prog_rx {
                            let is_final = p.processed >= p.total_discovered;
                            if !is_final && last_push.is_some_and(|t| t.elapsed() < min_gap) {
                                continue;
                            }
                            last_push = Some(Instant::now());
                            let status = format!(
                                "掃描中 {}/{}（新增 {} / 略過 {}）",
                                p.processed,
                                p.total_discovered,
                                p.added_or_updated,
                                p.skipped_unchanged
                            );
                            let _ = slint::invoke_from_event_loop(move || {
                                with_controller(|ctrl| {
                                    if let Some(win) = ctrl.win.upgrade() {
                                        win.set_scan_status_text(status.into());
                                    }
                                });
                            });
                        }
                    });

                    let result = Database::open(&db_path)
                        .map_err(doujinvault_core::error::CoreError::from)
                        .and_then(|mut bg_db| {
                            scan_library_roots_with_quality(
                                &mut bg_db,
                                &roots,
                                &thumbs_dir,
                                thumb_preset,
                                dict.as_deref(),
                                Some(&prog_tx),
                                Some(&cancel),
                            )
                        });
                    drop(prog_tx);
                    // Wait for all progress events to be dispatched before posting completion.
                    let _ = prog_relay.join();
                    result
                }));

                let _ = slint::invoke_from_event_loop(move || {
                    with_controller(|ctrl| ctrl.finish_background_scan(outcome));
                });
            });

        if let Err(e) = spawn_res {
            self.is_scanning = false;
            self.scan_cancel = None;
            if let Some(win) = self.win.upgrade() {
                win.set_is_scanning(false);
                win.set_scan_status_text(slint::SharedString::new());
            }
            self.show_toast(&format!("無法啟動掃描執行緒：{e}"));
        }
    }

    fn finish_background_scan(
        &mut self,
        outcome: std::thread::Result<
            Result<doujinvault_core::scanner::ScanReport, doujinvault_core::error::CoreError>,
        >,
    ) {
        self.is_scanning = false;
        self.scan_cancel = None;
        if let Some(win) = self.win.upgrade() {
            win.set_is_scanning(false);
            win.set_scan_status_text(slint::SharedString::new());
        }
        match outcome {
            Ok(Ok(rep)) => {
                let warn_note = if rep.warnings.is_empty() {
                    String::new()
                } else {
                    self.write_scan_warnings_log(&rep.warnings);
                    format!(
                        "，略過 {} 項警告（詳見 scan_warnings.log）",
                        rep.warnings.len()
                    )
                };
                let msg = format!(
                    "掃描完成：新增/更新 {} 本、未變更 {} 本、移除 {} 本{warn_note}",
                    rep.added_or_updated, rep.skipped_unchanged, rep.removed_missing
                );
                let kind = if rep.warnings.is_empty() { 1 } else { 2 };
                self.set_persistent_task_result(&msg, kind);
                self.show_toast(&msg);
                self.refresh_sidebar();
                self.refresh_library();
            }
            Ok(Err(e)) => {
                let msg = format!("掃描失敗：{e}");
                self.set_persistent_task_result(&msg, 2);
                self.show_toast(&msg);
            }
            Err(payload) => {
                let msg = format!(
                    "掃描發生非預期異常（已寫入 crash.log）：{}",
                    format_panic_payload(payload.as_ref())
                );
                self.set_persistent_task_result(&msg, 2);
                self.show_toast(&msg);
            }
        }
    }

    pub(super) fn toggle_batch_smart_match(&mut self) {
        if let Some(cancel) = &self.batch_cancel {
            if !cancel.swap(true, Ordering::AcqRel) {
                self.show_toast("正在停止智能批量補全，請稍候...");
                if let Some(win) = self.win.upgrade() {
                    win.set_batch_match_text("正在停止智能補全...".into());
                }
            }
            return;
        }

        let unmatched = match self.db.list_unmatched_books() {
            Ok(list) if !list.is_empty() => list,
            Ok(_) => {
                self.show_toast("目前沒有待補全的未匹配同人本（已查無結果者已自動略過）");
                return;
            }
            Err(e) => {
                self.show_toast(&format!("讀取未匹配書單失敗：{e}"));
                return;
            }
        };

        self.start_batch_match_job(BatchMode::SmartMultiSource, unmatched);
    }

    pub(super) fn start_not_found_batch_job(&mut self, mode: BatchMode) {
        if self.batch_cancel.is_some() {
            self.show_toast("已有批量補全任務正在執行中");
            return;
        }
        let targets = match self.db.list_nh_not_found_books() {
            Ok(list) if !list.is_empty() => list,
            Ok(_) => {
                self.show_toast("目前沒有待處理的「查無結果」本子");
                return;
            }
            Err(e) => {
                self.show_toast(&format!("讀取查無結果書單失敗：{e}"));
                return;
            }
        };

        self.start_batch_match_job(mode, targets);
    }

    /// Run smart multi-source batch match strictly on a specific list of book IDs (`#4`, `#15`).
    pub(super) fn start_targeted_batch_match(&mut self, book_ids: &[i64], label: &str) {
        if self.batch_cancel.is_some() {
            self.show_toast("已有批量補全任務正在執行中");
            return;
        }
        let targets = match self.db.list_books_for_batch_match_by_ids(book_ids) {
            Ok(list) if !list.is_empty() => list,
            Ok(_) => {
                self.show_toast(&format!("{label} 沒有可補全的作品"));
                return;
            }
            Err(e) => {
                self.show_toast(&format!("讀取{label}失敗：{e}"));
                return;
            }
        };
        self.start_batch_match_job(BatchMode::SmartMultiSource, targets);
    }

    fn start_batch_match_job(&mut self, mode: BatchMode, targets: Vec<UnmatchedBookRow>) {
        let cancel = Arc::new(AtomicBool::new(false));
        self.batch_cancel = Some(Arc::clone(&cancel));
        let cfg = self.online_cfg();
        let db_path = self.db_path.clone();
        let thumbs_dir = self.thumbs_dir.clone();
        let log_path = self.batch_log_path();
        let dict = self.translation_dict.clone();
        let run_opts = BatchRunOptions {
            auto_fallback_ehentai: self.settings.auto_fallback_ehentai,
        };
        let total = targets.len();
        let thread_name = match mode {
            BatchMode::SmartMultiSource => "dv-batch-matcher",
            BatchMode::EHentaiOnly => "dv-eh-batch-matcher",
        };
        let startup_label = match mode {
            BatchMode::SmartMultiSource => format!("智能補全啟動中 (0/{total})..."),
            BatchMode::EHentaiOnly => format!("E-Hentai 補全啟動中 (0/{total})..."),
        };

        if let Some(win) = self.win.upgrade() {
            win.set_is_batch_matching(true);
            win.set_batch_status_kind(0);
            win.set_batch_match_text(startup_label.into());
            win.set_has_batch_log(log_path.is_file());
        }

        let spawn_res = std::thread::Builder::new()
            .name(thread_name.to_string())
            .spawn(move || {
                let run_result =
                    std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                        let mut bg_db = Database::open(&db_path)
                            .map_err(|e| format!("背景執行緒無法開啟資料庫：{e}"))?;
                        let aliases = bg_db.learn_artist_aliases().unwrap_or_default();
                        let provider = LiveMetadataProvider::with_aliases(&cfg, aliases)
                            .with_thumbs_dir(thumbs_dir);
                        let min_gap = Duration::from_millis(PROGRESS_THROTTLE_MS);
                        let mut last_push: Option<Instant> = None;
                        let mut log_marked = false;
                        Ok(run_online_batch_match_with_options(
                            &mut bg_db,
                            &targets,
                            mode,
                            run_opts,
                            &provider,
                            dict.as_deref(),
                            Some(cancel.as_ref()),
                            Some(&log_path),
                            |prog| {
                                let is_final = prog.processed >= prog.total;
                                if !is_final && last_push.is_some_and(|t| t.elapsed() < min_gap) {
                                    return;
                                }
                                last_push = Some(Instant::now());
                                let mark_log = !log_marked;
                                log_marked = true;
                                let text = prog.format_status_line(mode);
                                let _ = slint::invoke_from_event_loop(move || {
                                    with_controller(|ctrl| {
                                        if let Some(win) = ctrl.win.upgrade() {
                                            win.set_batch_match_text(text.into());
                                            if mark_log {
                                                win.set_has_batch_log(true);
                                            }
                                        }
                                    });
                                });
                            },
                        ))
                    }));

                let _ = slint::invoke_from_event_loop(move || {
                    with_controller(|ctrl| ctrl.finish_batch_match_job(mode, run_result));
                });
            });

        if let Err(e) = spawn_res {
            self.batch_cancel = None;
            if let Some(win) = self.win.upgrade() {
                win.set_is_batch_matching(false);
            }
            let msg = format!("無法啟動批量補全執行緒：{e}");
            self.set_persistent_task_result(&msg, 2);
            self.show_toast(&msg);
        }
    }

    fn finish_batch_match_job(
        &mut self,
        mode: BatchMode,
        run_result: std::thread::Result<
            Result<doujinvault_core::metadata::batch_matcher::BatchSummary, String>,
        >,
    ) {
        self.batch_cancel = None;
        if let Some(win) = self.win.upgrade() {
            win.set_is_batch_matching(false);
        }
        self.refresh_sidebar();
        self.refresh_library();
        match run_result {
            Ok(Ok(summary)) => {
                let summary_line = summary.format_summary_line(mode);
                let kind = if summary.has_warning_or_error() { 2 } else { 1 };
                self.set_persistent_task_result(&summary_line, kind);
                self.show_toast(&summary_line);
            }
            Ok(Err(err)) => {
                self.set_persistent_task_result(&err, 2);
                self.show_toast(&err);
            }
            Err(payload) => {
                let msg = format!(
                    "批量補全發生非預期異常（已寫入 crash.log）：{}",
                    format_panic_payload(payload.as_ref())
                );
                self.set_persistent_task_result(&msg, 2);
                self.show_toast(&msg);
            }
        }
    }

    pub(super) fn restore_last_batch_status(&self) {
        let Some(win) = self.win.upgrade() else {
            return;
        };
        let log_path = self.batch_log_path();
        win.set_has_batch_log(log_path.is_file());

        match self.db.load_kv_setting(LAST_BATCH_SUMMARY_KEY) {
            Ok(Some(saved)) if !saved.trim().is_empty() => {
                let kind = self
                    .db
                    .load_kv_setting(LAST_BATCH_KIND_KEY)
                    .ok()
                    .flatten()
                    .and_then(|v| v.parse::<i32>().ok())
                    .unwrap_or(1);
                win.set_batch_status_kind(kind);
                win.set_batch_match_text(saved.into());
            }
            Ok(None) => {
                if let Some(last_line) = read_last_summary_from_log(&log_path) {
                    win.set_batch_status_kind(1);
                    win.set_batch_match_text(last_line.into());
                }
            }
            _ => {}
        }
    }

    pub(super) fn set_persistent_task_result(&self, text: &str, status_kind: i32) {
        if let Err(err) = self.db.save_kv_setting(LAST_BATCH_SUMMARY_KEY, text) {
            eprintln!("[dv-tasks] save summary failed: {err}");
        }
        if let Err(err) = self
            .db
            .save_kv_setting(LAST_BATCH_KIND_KEY, &status_kind.to_string())
        {
            eprintln!("[dv-tasks] save status kind failed: {err}");
        }
        if let Some(win) = self.win.upgrade() {
            win.set_batch_status_kind(status_kind);
            win.set_batch_match_text(text.into());
            win.set_has_batch_log(self.batch_log_path().is_file());
        }
    }

    pub(super) fn dismiss_batch_status(&self) {
        if let Err(err) = self.db.save_kv_setting(LAST_BATCH_SUMMARY_KEY, "") {
            eprintln!("[dv-tasks] dismiss status failed: {err}");
        }
        if let Some(win) = self.win.upgrade() {
            win.set_batch_match_text(slint::SharedString::new());
            win.set_batch_status_kind(0);
        }
    }

    pub(super) fn open_batch_log(&self) {
        let path = self.batch_log_path();
        if !win_platform::open_local_file(&path) {
            self.show_toast("目前尚無可開啟的批量補全日誌 (batch_match.log)");
        }
    }

    pub(super) fn copy_batch_status(&self) {
        if let Some(win) = self.win.upgrade() {
            let text = win.get_batch_match_text().to_string();
            self.copy_text_with_toast(&text, "執行結果");
        }
    }

    fn write_scan_warnings_log(&self, warnings: &[String]) {
        const MAX_LINES: usize = 1000;
        const MAX_BYTES: usize = 256 * 1024;

        let path = self.data_dir.join("scan_warnings.log");
        let mut out = String::new();
        for line in warnings.iter().take(MAX_LINES) {
            if out.len().saturating_add(line.len()).saturating_add(2) > MAX_BYTES {
                break;
            }
            out.push_str(line);
            out.push_str("\r\n");
        }
        if warnings.len() > MAX_LINES {
            out.push_str(&format!(
                "... 其餘 {} 項警告已省略 ...\r\n",
                warnings.len() - MAX_LINES
            ));
        }
        if let Err(err) = std::fs::write(&path, out) {
            eprintln!("[dv-scan] write scan_warnings.log failed: {err}");
        }
    }
}
