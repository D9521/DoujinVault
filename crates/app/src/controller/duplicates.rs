//! Duplicate book detection UI controller (#14), metadata readiness guide (#15),
//! and zero-polling folder watcher lifecycle management (#14).

use super::{AppController, with_controller};
use crate::folder_watcher::FolderWatcher;
use crate::{DuplicateBookItem, DuplicateGroupItem, MainWindow};
use doujinvault_core::model::DuplicateReason;
use slint::{ModelRc, VecModel};
use std::path::PathBuf;

impl AppController {
    // ── Duplicate Book Detector (#14) ────────────────────────────────────────

    pub(super) fn open_duplicates_dialog(&mut self) {
        self.refresh_duplicates_dialog();
        if let Some(win) = self.win.upgrade() {
            win.set_show_duplicates(true);
        }
    }

    pub(super) fn refresh_duplicates_dialog(&mut self) {
        let Some(win) = self.win.upgrade() else {
            return;
        };
        let groups = match self.db.find_duplicate_groups() {
            Ok(g) => g,
            Err(e) => {
                self.show_toast(&format!("重複檢測失敗：{e}"));
                return;
            }
        };
        let mode = self.settings.title_display_mode;
        let mut total_books = 0i32;
        let ui_groups: Vec<DuplicateGroupItem> = groups
            .into_iter()
            .map(|grp| {
                let reason_label = match grp.reason {
                    DuplicateReason::ExactCoverSha1 => {
                        let short_sha: String = grp.key.chars().take(10).collect();
                        format!(
                            "完全相同封面（SHA-1: {short_sha}… · {} 本）",
                            grp.books.len()
                        )
                    }
                    DuplicateReason::SimilarTitle => {
                        format!("相同標準化標題（{} 本）", grp.books.len())
                    }
                };
                total_books += grp.books.len() as i32;
                let books: Vec<DuplicateBookItem> = grp
                    .books
                    .into_iter()
                    .map(|b| {
                        let title = b.display_title(mode).to_string();
                        let file_path = self
                            .db
                            .get_book_detail(b.id)
                            .map(|d| d.file_path)
                            .unwrap_or_default();
                        DuplicateBookItem {
                            id: b.id as i32,
                            title: title.into(),
                            format_badge: b.file_format.display_badge().into(),
                            page_count: b.page_count as i32,
                            file_path: file_path.into(),
                        }
                    })
                    .collect();
                DuplicateGroupItem {
                    reason_label: reason_label.into(),
                    books: ModelRc::new(VecModel::from(books)),
                }
            })
            .collect();

        win.set_duplicate_total_books(total_books);
        win.set_duplicate_groups(ModelRc::new(VecModel::from(ui_groups)));
    }

    pub(super) fn remove_duplicate_book_record(&mut self, book_id: i64) {
        self.remove_single_book_record(book_id);
        self.refresh_duplicates_dialog();
    }

    // ── Metadata Setup Readiness Overview (#15) ──────────────────────────────

    pub(super) fn sync_metadata_health_to_ui(&self, win: &MainWindow) {
        let has_api = !self.settings.nhentai_api_key.trim().is_empty();
        let api_msg = if has_api {
            "nhentai API Key 已填入（智能補全將優先透過官方 v2 API 精準讀取完整標籤）"
        } else {
            "尚未設定 nhentai API Key（建議於 nhentai 帳號設定產生填入；留空時仍可自動降級至 E-Hentai 封面雜湊反查）"
        };

        let dict_path = self.settings.eh_translation_path.trim();
        let (dict_ok, dict_msg) = if let Some(dict) = &self.translation_dict {
            (
                true,
                format!(
                    "中文標籤字典已就緒（已載入 {} 筆 EhTagTranslation 詞條）",
                    dict.len()
                ),
            )
        } else if !dict_path.is_empty() && !PathBuf::from(dict_path).is_file() {
            (
                false,
                format!("中文標籤字典路徑不存在：{dict_path}（請重新瀏覽指定 db.text.json）"),
            )
        } else {
            (
                false,
                "尚未匯入 EhTagTranslation 中文標籤字典（選配：下載 db.text.json 後點下方「瀏覽 → 套用翻譯」）"
                    .to_string(),
            )
        };

        let offline_path = self.settings.offline_db_path.trim();
        let sidecar_path = self.offline_sidecar_path();
        let (offline_ok, offline_msg) = if offline_path.is_empty() {
            (
                false,
                "離線元資料庫：未設定（選配：可匯入 E-Hentai api_dump.sqlite 進行零聯網秒配與模糊搜尋）"
                    .to_string(),
            )
        } else if PathBuf::from(offline_path).is_file() {
            let idx_note = match doujinvault_core::metadata::offline_db::inspect_offline_sidecar(
                std::path::Path::new(offline_path),
                &sidecar_path,
            ) {
                doujinvault_core::metadata::offline_db::OfflineSidecarStatus::Ready {
                    indexed_rows,
                    ..
                } => format!("（模糊索引已就緒 · {indexed_rows} 筆）"),
                doujinvault_core::metadata::offline_db::OfflineSidecarStatus::Stale => {
                    "（模糊索引已過期，建議重建）".to_string()
                }
                _ => "（尚未建置模糊索引，仍可直接串流秒配）".to_string(),
            };
            (
                true,
                format!("離線元資料庫已就緒：{offline_path} {idx_note}"),
            )
        } else {
            (false, format!("離線元資料庫路徑找不到檔案：{offline_path}"))
        };

        win.set_settings_meta_health_api(api_msg.into());
        win.set_settings_meta_health_api_ok(has_api);
        win.set_settings_meta_health_dict(dict_msg.into());
        win.set_settings_meta_health_dict_ok(dict_ok);
        win.set_settings_meta_health_offline(offline_msg.into());
        win.set_settings_meta_health_offline_ok(offline_ok);
    }

    // ── Zero-Polling Folder Watcher Lifecycle (#14) ──────────────────────────

    pub(super) fn sync_folder_watcher(&mut self) {
        if let Some(mut watcher) = self.folder_watcher.take() {
            watcher.stop();
        }
        if !self.settings.watch_library_folders {
            return;
        }
        let roots: Vec<PathBuf> = self
            .db
            .list_library_roots()
            .unwrap_or_default()
            .into_iter()
            .map(|r| PathBuf::from(r.path))
            .collect();
        if roots.is_empty() {
            return;
        }
        self.folder_watcher = Some(FolderWatcher::start(roots, || {
            let _ = slint::invoke_from_event_loop(|| {
                with_controller(|ctrl| {
                    if !ctrl.is_scanning {
                        ctrl.start_background_scan();
                    }
                });
            });
        }));
    }
}
