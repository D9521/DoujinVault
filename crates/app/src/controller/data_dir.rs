//! Settings UI workflow for choosing, resetting, and safely migrating the
//! persistent DoujinVault data directory across Scoop / archive upgrades.

use super::{AppController, format_panic_payload, with_controller};
use crate::MainWindow;
use doujinvault_core::error::CoreError;
use doujinvault_core::scanner::{
    DataDirMigrationReport, DataDirSource, clear_custom_data_dir_override, default_system_data_dir,
    load_custom_data_dir_override, migrate_data_dir_contents, paths_refer_to_same_dir,
    save_custom_data_dir_override, validate_target_data_dir,
};
use std::path::{Path, PathBuf};

#[derive(Debug, Clone)]
pub(super) enum PendingDataDirChange {
    Custom(PathBuf),
    ResetToDefault(PathBuf),
}

impl PendingDataDirChange {
    pub(super) fn target_path(&self) -> &Path {
        match self {
            Self::Custom(p) | Self::ResetToDefault(p) => p.as_path(),
        }
    }
}

fn apply_data_dir_pointer(change: &PendingDataDirChange) -> Result<PathBuf, CoreError> {
    match change {
        PendingDataDirChange::Custom(path) => save_custom_data_dir_override(path),
        PendingDataDirChange::ResetToDefault(default_path) => {
            clear_custom_data_dir_override()?;
            Ok(default_path.clone())
        }
    }
}

impl AppController {
    pub(super) fn sync_data_dir_ui(&self, win: &MainWindow) {
        win.set_settings_data_dir_path(self.data_dir.to_string_lossy().into_owned().into());

        let locked = self.data_dir_source.is_externally_locked();
        let has_custom = load_custom_data_dir_override().is_some();
        let source_text = match self.data_dir_source {
            DataDirSource::EnvOverride => {
                "目前模式：環境變數 (DOUJINVAULT_DATA_DIR)（由外部環境鎖定，無法於此修改）"
                    .to_string()
            }
            DataDirSource::PortableMarker => {
                "目前模式：便攜模式（程式目錄存在 portable 標記檔；若要自訂目錄請先移除該檔案）"
                    .to_string()
            }
            other => format!(
                "目前模式：{}（自訂路徑儲存於系統使用者目錄，透過 Scoop 更新程式不會遺失資料）",
                other.display_label()
            ),
        };

        win.set_settings_data_dir_source_text(source_text.into());
        win.set_settings_data_dir_can_change(!locked);
        win.set_settings_data_dir_has_custom(has_custom);
        win.set_settings_data_dir_is_migrating(self.is_migrating_data_dir);
        win.set_settings_data_dir_status_text(self.data_dir_status_text.clone().into());

        if let Some(pending) = &self.pending_data_dir_target {
            let target = pending.target_path();
            win.set_settings_data_dir_show_confirm(true);
            win.set_settings_data_dir_pending_target(target.to_string_lossy().into_owned().into());
            win.set_settings_data_dir_target_has_db(target.join("doujinvault.sqlite").is_file());
        } else {
            win.set_settings_data_dir_show_confirm(false);
            win.set_settings_data_dir_pending_target(slint::SharedString::new());
            win.set_settings_data_dir_target_has_db(false);
        }
    }

    /// Pre-flight check called before opening the native folder picker dialog
    /// (kept separate so the modal COM dialog never runs inside a RefCell borrow).
    pub(super) fn can_choose_data_dir(&mut self) -> bool {
        if self.is_migrating_data_dir {
            self.show_toast("資料目錄正在複製遷移中，請稍候");
            return false;
        }
        if self.data_dir_source == DataDirSource::EnvOverride {
            self.show_toast("目前已由環境變數 DOUJINVAULT_DATA_DIR 指定資料目錄");
            return false;
        }
        if self.data_dir_source == DataDirSource::PortableMarker {
            self.show_toast(
                "目前為便攜模式（程式目錄存在 portable 檔案），請先移除該檔案再自訂目錄",
            );
            return false;
        }
        if self.has_active_data_writers() {
            self.show_toast("請等待目前掃描、匹配或縮圖重建完成後再變更資料目錄");
            return false;
        }
        true
    }

    fn has_active_data_writers(&self) -> bool {
        self.is_scanning
            || self.offline_match_cancel.is_some()
            || self.offline_index_cancel.is_some()
            || self.batch_cancel.is_some()
            || self.thumb_rebuild_cancel.is_some()
    }

    pub(super) fn stage_data_dir_change(&mut self, chosen: PathBuf) {
        if !self.can_choose_data_dir() {
            return;
        }
        let validated = match validate_target_data_dir(&self.data_dir, &chosen) {
            Ok(p) => p,
            Err(err) => {
                self.show_toast(&err.to_string());
                return;
            }
        };
        let default_dir = default_system_data_dir();
        let pending = if paths_refer_to_same_dir(&validated, &default_dir) {
            PendingDataDirChange::ResetToDefault(validated)
        } else {
            PendingDataDirChange::Custom(validated)
        };
        self.pending_data_dir_target = Some(pending);
        if let Some(win) = self.win.upgrade() {
            self.sync_data_dir_ui(&win);
        }
    }

    pub(super) fn stage_reset_data_dir(&mut self) {
        if !self.can_choose_data_dir() {
            return;
        }
        let default_dir = default_system_data_dir();
        if paths_refer_to_same_dir(&self.data_dir, &default_dir) {
            match clear_custom_data_dir_override() {
                Ok(()) => {
                    self.pending_data_dir_target = None;
                    self.data_dir_status_text =
                        format!("已恢復系統預設資料目錄：{}", default_dir.display());
                    self.show_toast("已恢復使用系統預設資料目錄");
                }
                Err(err) => self.show_toast(&format!("清除自訂資料目錄設定失敗：{err}")),
            }
            if let Some(win) = self.win.upgrade() {
                self.sync_data_dir_ui(&win);
            }
            return;
        }

        if let Err(err) = validate_target_data_dir(&self.data_dir, &default_dir) {
            self.show_toast(&err.to_string());
            return;
        }
        self.pending_data_dir_target = Some(PendingDataDirChange::ResetToDefault(default_dir));
        if let Some(win) = self.win.upgrade() {
            self.sync_data_dir_ui(&win);
        }
    }

    pub(super) fn cancel_data_dir_change(&mut self) {
        if self.is_migrating_data_dir {
            self.show_toast("正在複製資料中，請稍候完成");
            return;
        }
        self.pending_data_dir_target = None;
        if let Some(win) = self.win.upgrade() {
            self.sync_data_dir_ui(&win);
        }
    }

    pub(super) fn confirm_data_dir_change(&mut self, copy_existing: bool) {
        if !self.can_choose_data_dir() {
            return;
        }
        let Some(pending) = self.pending_data_dir_target.clone() else {
            return;
        };

        let target_has_db = pending.target_path().join("doujinvault.sqlite").is_file();
        if !copy_existing || target_has_db {
            match apply_data_dir_pointer(&pending) {
                Ok(saved_path) => {
                    self.pending_data_dir_target = None;
                    self.data_dir_status_text = format!(
                        "下次重啟生效：{}（請關閉並重新啟動 DoujinVault）",
                        saved_path.display()
                    );
                    self.show_toast("已更新資料目錄設定，請重新啟動 DoujinVault 生效");
                }
                Err(err) => {
                    self.show_toast(&format!("儲存資料目錄設定失敗：{err}"));
                }
            }
            if let Some(win) = self.win.upgrade() {
                self.sync_data_dir_ui(&win);
            }
            return;
        }

        // Flush any dirty settings or reader progress before snapshotting SQLite.
        self.is_migrating_data_dir = true;
        if let Some(win) = self.win.upgrade() {
            self.sync_data_dir_ui(&win);
        }

        let src_dir = self.data_dir.clone();
        let spawn_res = std::thread::Builder::new()
            .name("dv-data-dir-migrate".to_string())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(move || {
                    let report = migrate_data_dir_contents(&src_dir, pending.target_path())?;
                    let saved_path = apply_data_dir_pointer(&pending)?;
                    Ok::<(PathBuf, DataDirMigrationReport), CoreError>((saved_path, report))
                }));
                let _ = slint::invoke_from_event_loop(move || {
                    with_controller(|ctrl| ctrl.finish_data_dir_migration(outcome));
                });
            });

        if let Err(err) = spawn_res {
            self.is_migrating_data_dir = false;
            self.show_toast(&format!("無法啟動資料遷移執行緒：{err}"));
            if let Some(win) = self.win.upgrade() {
                self.sync_data_dir_ui(&win);
            }
        }
    }

    fn finish_data_dir_migration(
        &mut self,
        outcome: std::thread::Result<Result<(PathBuf, DataDirMigrationReport), CoreError>>,
    ) {
        self.is_migrating_data_dir = false;
        match outcome {
            Ok(Ok((saved_path, report))) => {
                self.pending_data_dir_target = None;
                let db_note = if report.copied_database {
                    "已複製資料庫"
                } else {
                    "保留既有資料庫"
                };
                self.data_dir_status_text = format!(
                    "已完成遷移（{db_note}、縮圖 {} 張）→ 下次重啟生效：{}（請重新啟動 DoujinVault）",
                    report.copied_thumbs,
                    saved_path.display()
                );
                self.show_toast("資料目錄遷移完成，請重新啟動 DoujinVault 生效");
            }
            Ok(Err(err)) => {
                self.show_toast(&format!("資料目錄遷移失敗：{err}"));
            }
            Err(payload) => {
                self.show_toast(&format!(
                    "資料目錄遷移發生非預期異常（已寫入 crash.log）：{}",
                    format_panic_payload(payload.as_ref())
                ));
            }
        }
        if let Some(win) = self.win.upgrade() {
            self.sync_data_dir_ui(&win);
        }
    }
}
