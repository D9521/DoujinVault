//! Offline E-Hentai `api_dump.sqlite` controller: FTS5 trigram sidecar status & cancellable
//! builder, plus cancellable three-path offline batch matcher with throttled UI progress.

use super::{AppController, PROGRESS_THROTTLE_MS, format_panic_payload, with_controller};
use crate::MainWindow;
use crate::ui_helpers::format_bytes;
use doujinvault_core::db::Database;
use doujinvault_core::metadata::offline_db::{
    OfflineMatchProgress, OfflineMatchSummary, OfflineSidecarProgress, OfflineSidecarReport,
    OfflineSidecarStatus, build_offline_sidecar_index, inspect_offline_sidecar,
    run_offline_batch_match_with_options,
};
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::time::{Duration, Instant};

impl AppController {
    pub(super) fn resolve_ui_offline_db_path(&self) -> String {
        self.win
            .upgrade()
            .map(|w| w.get_settings_offline_db().trim().to_string())
            .filter(|p| !p.is_empty())
            .unwrap_or_else(|| self.settings.offline_db_path.trim().to_string())
    }

    pub(super) fn sync_offline_db_status_to_ui(&self, win: &MainWindow) {
        let offline_raw = win.get_settings_offline_db().trim().to_string();
        let offline_path_str = if offline_raw.is_empty() {
            self.settings.offline_db_path.trim()
        } else {
            offline_raw.as_str()
        };
        let sidecar_path = self.offline_sidecar_path();
        let status = if offline_path_str.is_empty() {
            OfflineSidecarStatus::NotConfigured
        } else {
            inspect_offline_sidecar(Path::new(offline_path_str), &sidecar_path)
        };

        let (ready, msg) = match status {
            OfflineSidecarStatus::NotConfigured => (
                false,
                "尚未設定有效的離線元資料庫檔案（選擇後可直接批量秒配或建置本地模糊索引）"
                    .to_string(),
            ),
            OfflineSidecarStatus::Missing => (
                false,
                "模糊索引狀態：尚未建置（未建置仍可串流搜尋；建置本地 FTS5 索引後單本查詢 < 50ms）"
                    .to_string(),
            ),
            OfflineSidecarStatus::Stale => (
                false,
                "模糊索引狀態：已過期（來源 api_dump.sqlite 已變更，建議點擊「建置模糊索引」重建）"
                    .to_string(),
            ),
            OfflineSidecarStatus::Ready {
                indexed_rows,
                sidecar_bytes,
            } => (
                true,
                format!(
                    "模糊索引已就緒：已索引 {} 筆畫廊（本地索引 {}，單本離線搜尋 < 50ms）",
                    indexed_rows,
                    format_bytes(sidecar_bytes)
                ),
            ),
        };

        win.set_settings_offline_index_ready(ready);
        win.set_settings_offline_index_status(msg.into());
        win.set_settings_is_building_offline_index(self.offline_index_cancel.is_some());
        win.set_settings_is_offline_matching(self.offline_match_cancel.is_some());
    }

    pub(super) fn toggle_build_offline_index(&mut self) {
        if let Some(cancel) = &self.offline_index_cancel {
            if !cancel.swap(true, Ordering::AcqRel) {
                self.show_toast("正在停止建置離線模糊索引...");
                if let Some(win) = self.win.upgrade() {
                    win.set_settings_offline_task_status("正在停止建置模糊索引，請稍候...".into());
                }
            }
            return;
        }
        if self.offline_match_cancel.is_some() {
            self.show_toast("離線批量秒配正在執行中，請等待完成或先停止");
            return;
        }

        let offline_path_str = self.resolve_ui_offline_db_path();
        let offline_path = PathBuf::from(&offline_path_str);
        if offline_path_str.is_empty() || !offline_path.is_file() {
            self.show_toast("請先選擇有效的離線元資料庫 (api_dump.sqlite)");
            return;
        }

        let cancel = Arc::new(AtomicBool::new(false));
        self.offline_index_cancel = Some(Arc::clone(&cancel));
        let sidecar_path = self.offline_sidecar_path();

        if let Some(win) = self.win.upgrade() {
            win.set_settings_is_building_offline_index(true);
            win.set_settings_offline_task_status(
                "正在背景建置本地 FTS5 模糊索引（嚴格唯讀來源檔）...".into(),
            );
        }

        let spawn_res = std::thread::Builder::new()
            .name("dv-offline-index".to_string())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    let min_gap = Duration::from_millis(PROGRESS_THROTTLE_MS);
                    let mut last_push: Option<Instant> = None;
                    build_offline_sidecar_index(
                        &offline_path,
                        &sidecar_path,
                        Some(cancel.as_ref()),
                        |prog: OfflineSidecarProgress| {
                            let is_final = prog.estimated_total_rows > 0
                                && prog.indexed_rows >= prog.estimated_total_rows;
                            if !is_final && last_push.is_some_and(|t| t.elapsed() < min_gap) {
                                return;
                            }
                            last_push = Some(Instant::now());
                            let text = format_sidecar_progress(prog);
                            let _ = slint::invoke_from_event_loop(move || {
                                with_controller(|ctrl| {
                                    if let Some(win) = ctrl.win.upgrade() {
                                        win.set_settings_offline_task_status(text.into());
                                    }
                                });
                            });
                        },
                    )
                }));
                let _ = slint::invoke_from_event_loop(move || {
                    with_controller(|ctrl| ctrl.finish_build_offline_index(outcome));
                });
            });

        if let Err(e) = spawn_res {
            self.offline_index_cancel = None;
            if let Some(win) = self.win.upgrade() {
                win.set_settings_is_building_offline_index(false);
                win.set_settings_offline_task_status(format!("無法啟動索引建置執行緒：{e}").into());
            }
            self.show_toast(&format!("無法啟動索引建置執行緒：{e}"));
        }
    }

    fn finish_build_offline_index(
        &mut self,
        outcome: std::thread::Result<
            Result<OfflineSidecarReport, doujinvault_core::error::MetadataError>,
        >,
    ) {
        self.offline_index_cancel = None;
        let msg = match outcome {
            Ok(Ok(rep)) if rep.cancelled => {
                format!(
                    "已取消建置離線模糊索引（已掃描 {} 筆，未覆蓋舊索引）",
                    rep.indexed_rows
                )
            }
            Ok(Ok(rep)) => format!(
                "離線模糊索引建置完成：共索引 {} 筆畫廊，耗時 {:.1} 秒",
                rep.indexed_rows,
                (rep.elapsed_ms as f64) / 1000.0
            ),
            Ok(Err(e)) => format!("離線模糊索引建置失敗：{e}"),
            Err(payload) => format!(
                "離線模糊索引建置發生非預期異常（已寫入 crash.log）：{}",
                format_panic_payload(payload.as_ref())
            ),
        };

        if let Some(win) = self.win.upgrade() {
            win.set_settings_is_building_offline_index(false);
            win.set_settings_offline_task_status(msg.clone().into());
            self.sync_offline_db_status_to_ui(&win);
            self.sync_metadata_health_to_ui(&win);
        }
        self.show_toast(&msg);
    }

    pub(super) fn toggle_offline_batch_match(&mut self) {
        if let Some(cancel) = &self.offline_match_cancel {
            if !cancel.swap(true, Ordering::AcqRel) {
                self.show_toast("正在停止離線批量秒配...");
                if let Some(win) = self.win.upgrade() {
                    win.set_settings_offline_task_status("正在停止離線批量秒配...".into());
                }
            }
            return;
        }
        if self.offline_index_cancel.is_some() {
            self.show_toast("模糊索引建置中，請等待完成或先停止建置");
            return;
        }

        let offline_path_str = self.resolve_ui_offline_db_path();
        let offline_path = PathBuf::from(&offline_path_str);
        if offline_path_str.is_empty() || !offline_path.is_file() {
            self.show_toast("請先選擇有效的離線元資料庫 (api_dump.sqlite)");
            return;
        }

        let cancel = Arc::new(AtomicBool::new(false));
        self.offline_match_cancel = Some(Arc::clone(&cancel));
        let db_path = self.db_path.clone();
        let sidecar_path = self.offline_sidecar_path();
        let dict = self.translation_dict.clone();

        if let Some(win) = self.win.upgrade() {
            win.set_settings_is_offline_matching(true);
            win.set_settings_offline_task_status(
                "正在背景執行三路離線秒配（SHA-1 ＋ 精確標題 ＋ 模糊重排）...".into(),
            );
        }
        self.show_toast("正在背景執行離線元數據批量秒配...");

        let spawn_res = std::thread::Builder::new()
            .name("dv-offline-match".to_string())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    let mut bg_db = Database::open(&db_path).map_err(|e| {
                        doujinvault_core::error::MetadataError::OfflineDb(e.to_string())
                    })?;
                    let min_gap = Duration::from_millis(PROGRESS_THROTTLE_MS);
                    let mut last_push: Option<Instant> = None;
                    run_offline_batch_match_with_options(
                        &mut bg_db,
                        &offline_path,
                        Some(&sidecar_path),
                        dict.as_deref(),
                        Some(cancel.as_ref()),
                        |prog: OfflineMatchProgress| {
                            let is_final = prog.estimated_total_rows > 0
                                && prog.scanned_rows >= prog.estimated_total_rows;
                            if !is_final && last_push.is_some_and(|t| t.elapsed() < min_gap) {
                                return;
                            }
                            last_push = Some(Instant::now());
                            let text = format_offline_match_progress(prog);
                            let _ = slint::invoke_from_event_loop(move || {
                                with_controller(|ctrl| {
                                    if let Some(win) = ctrl.win.upgrade() {
                                        win.set_settings_offline_task_status(text.into());
                                    }
                                });
                            });
                        },
                    )
                }));
                let _ = slint::invoke_from_event_loop(move || {
                    with_controller(|ctrl| ctrl.finish_offline_batch_match(outcome));
                });
            });

        if let Err(e) = spawn_res {
            self.offline_match_cancel = None;
            if let Some(win) = self.win.upgrade() {
                win.set_settings_is_offline_matching(false);
                win.set_settings_offline_task_status(format!("無法啟動離線秒配執行緒：{e}").into());
            }
            self.show_toast(&format!("無法啟動離線秒配執行緒：{e}"));
        }
    }

    fn finish_offline_batch_match(
        &mut self,
        outcome: std::thread::Result<
            Result<OfflineMatchSummary, doujinvault_core::error::MetadataError>,
        >,
    ) {
        self.offline_match_cancel = None;
        if let Some(win) = self.win.upgrade() {
            win.set_settings_is_offline_matching(false);
        }
        match outcome {
            Ok(Ok(sum)) if sum.cancelled => {
                let msg = format!(
                    "已停止離線批量秒配（耗時 {:.1} 秒，未寫入部分結果）",
                    (sum.elapsed_ms as f64) / 1000.0
                );
                if let Some(win) = self.win.upgrade() {
                    win.set_settings_offline_task_status(msg.clone().into());
                }
                self.show_toast(&msg);
            }
            Ok(Ok(sum)) => {
                let msg = format!(
                    "離線秒配完成：掃描 {} 本未匹配，補齊 {} 本（SHA-1: {} / 標題: {} / 模糊: {}），耗時 {:.1} 秒",
                    sum.scanned_unmatched,
                    sum.matched_count,
                    sum.matched_by_sha1,
                    sum.matched_by_exact_title,
                    sum.matched_by_fuzzy,
                    (sum.elapsed_ms as f64) / 1000.0
                );
                if let Some(win) = self.win.upgrade() {
                    win.set_settings_offline_task_status(msg.clone().into());
                }
                self.set_persistent_task_result(&msg, 1);
                self.show_toast(&msg);
                self.refresh_sidebar();
                self.refresh_library();
            }
            Ok(Err(e)) => {
                let msg = format!("離線秒配失敗：{e}");
                if let Some(win) = self.win.upgrade() {
                    win.set_settings_offline_task_status(msg.clone().into());
                }
                self.set_persistent_task_result(&msg, 2);
                self.show_toast(&msg);
            }
            Err(payload) => {
                let msg = format!(
                    "離線秒配發生非預期異常（已寫入 crash.log）：{}",
                    format_panic_payload(payload.as_ref())
                );
                if let Some(win) = self.win.upgrade() {
                    win.set_settings_offline_task_status(msg.clone().into());
                }
                self.set_persistent_task_result(&msg, 2);
                self.show_toast(&msg);
            }
        }
    }
}

fn format_sidecar_progress(prog: OfflineSidecarProgress) -> String {
    if prog.estimated_total_rows > 0 {
        let pct = ((prog.indexed_rows as f64 / prog.estimated_total_rows as f64) * 100.0)
            .clamp(0.0, 100.0);
        format!(
            "建置模糊索引中：{} / {} 筆 ({:.0}%)",
            prog.indexed_rows, prog.estimated_total_rows, pct
        )
    } else {
        format!("建置模糊索引中：已索引 {} 筆", prog.indexed_rows)
    }
}

fn format_offline_match_progress(prog: OfflineMatchProgress) -> String {
    if prog.estimated_total_rows > 0 {
        let pct = ((prog.scanned_rows as f64 / prog.estimated_total_rows as f64) * 100.0)
            .clamp(0.0, 100.0);
        format!(
            "離線秒配掃描中：{} / {} 筆 ({:.0}%) · 已命中 {} 本（SHA-1: {}）",
            prog.scanned_rows, prog.estimated_total_rows, pct, prog.matched_so_far, prog.sha1_hits
        )
    } else {
        format!(
            "離線秒配掃描中：已掃描 {} 筆 · 已命中 {} 本（SHA-1: {}）",
            prog.scanned_rows, prog.matched_so_far, prog.sha1_hits
        )
    }
}
