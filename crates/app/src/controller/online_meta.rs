//! View B online metadata import, nhentai/E-Hentai/custom searches, and candidate picker.

use super::{AppController, format_panic_payload, resolve_detail_search_inputs, with_controller};
use crate::CandidateItem;
use doujinvault_core::metadata::apply_translation_dict;
use doujinvault_core::metadata::filename_parser::normalize_title;
use doujinvault_core::metadata::online_fetcher::{
    CoverFingerprint, FetchedMetadata, fetch_by_reference, search_by_cover_saucenao,
    search_custom_source, search_ehentai_candidates_with_cover, smart_search_nhentai_with_cover,
};
use doujinvault_core::model::MetadataStatus;
use slint::{ModelRc, VecModel};

impl AppController {
    fn is_viewing_detail_book(&self, book_id: i64) -> bool {
        self.detail_book_id == Some(book_id)
            && self.win.upgrade().is_some_and(|w| w.get_active_view() == 1)
    }

    /// Unified background thread launcher for all single-book online metadata operations.
    fn spawn_detail_fetch<T, Work, Done>(
        &mut self,
        thread_name: &str,
        fail_prefix: &str,
        work: Work,
        on_done: Done,
    ) where
        T: Send + 'static,
        Work: FnOnce() -> T + Send + 'static,
        Done: FnOnce(&mut AppController, std::thread::Result<T>) + Send + 'static,
    {
        if let Some(win) = self.win.upgrade() {
            win.set_detail_is_fetching(true);
        }
        let spawn_res = std::thread::Builder::new()
            .name(thread_name.to_string())
            .spawn(move || {
                let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(work));
                let _ = slint::invoke_from_event_loop(move || {
                    with_controller(|ctrl| {
                        if let Some(win) = ctrl.win.upgrade() {
                            win.set_detail_is_fetching(false);
                        }
                        on_done(ctrl, outcome);
                    });
                });
            });
        if let Err(e) = spawn_res {
            if let Some(win) = self.win.upgrade() {
                win.set_detail_is_fetching(false);
            }
            self.show_toast(&format!("{fail_prefix}：{e}"));
        }
    }

    pub(super) fn start_online_import(&mut self, url_or_code: &str) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        if self
            .win
            .upgrade()
            .is_some_and(|w| w.get_detail_is_fetching())
        {
            return;
        }
        let input = url_or_code.trim().to_string();
        if input.is_empty() {
            return;
        }
        let cfg = self.online_cfg();

        self.spawn_detail_fetch(
            "dv-online-import",
            "無法啟動線上導入執行緒",
            move || fetch_by_reference(&input, &cfg),
            move |ctrl, outcome| match outcome {
                Ok(Ok(meta)) => {
                    if ctrl.persist_fetched_metadata(book_id, meta) {
                        ctrl.show_toast("已成功導入線上元數據");
                    }
                }
                Ok(Err(e)) => ctrl.show_toast(&format!("線上導入失敗：{e}")),
                Err(payload) => ctrl.show_toast(&format!(
                    "線上導入發生非預期異常（已寫入 crash.log）：{}",
                    format_panic_payload(payload.as_ref())
                )),
            },
        );
    }

    pub(super) fn start_nhentai_smart_search(&mut self) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        if self
            .win
            .upgrade()
            .is_some_and(|w| w.get_detail_is_fetching())
        {
            return;
        }
        let Ok(detail) = self.db.get_book_detail(book_id) else {
            return;
        };
        let (title, artists, lang_badge) = resolve_detail_search_inputs(&detail);
        let pages = detail.page_count;
        let cover_path = (!detail.thumb_rel_path.trim().is_empty())
            .then(|| self.thumbs_dir.join(&detail.thumb_rel_path));
        let cfg = self.online_cfg();
        let aliases = self.db.learn_artist_aliases().ok();

        self.spawn_detail_fetch(
            "dv-nh-search",
            "無法啟動查詢執行緒",
            move || {
                let cover_fp = cover_path.as_deref().and_then(CoverFingerprint::from_file);
                let mut list = smart_search_nhentai_with_cover(
                    &title,
                    &artists,
                    pages,
                    &lang_badge,
                    aliases.as_ref(),
                    cover_fp.as_ref(),
                    &cfg,
                    None,
                    3,
                )?;
                if list.is_empty()
                    && cfg.saucenao_api_key.is_some()
                    && let Some(ref cp) = cover_path
                    && let Ok(rescued) = search_by_cover_saucenao(
                        cp,
                        pages,
                        &lang_badge,
                        aliases.as_ref(),
                        &cfg,
                        None,
                    )
                {
                    list = rescued;
                }
                Ok::<Vec<FetchedMetadata>, doujinvault_core::error::MetadataError>(list)
            },
            move |ctrl, outcome| match outcome {
                Ok(Ok(list)) if !list.is_empty() => ctrl.present_candidates(book_id, list),
                Ok(Ok(_)) => {
                    if let Err(err) = ctrl.db.mark_book_nh_not_found(book_id, true) {
                        eprintln!("[dv-nh-search] mark nh_not_found failed: {err}");
                    }
                    if ctrl.is_viewing_detail_book(book_id) {
                        ctrl.open_book_detail(book_id);
                    }
                    ctrl.refresh_sidebar();
                    ctrl.show_toast(
                        "nhentai 查無此同人本元數據，請使用上方提示改由 E-Hentai 或第三方來源搜尋",
                    );
                }
                Ok(Err(e)) => ctrl.show_toast(&format!("nhentai 查詢失敗：{e}")),
                Err(payload) => ctrl.show_toast(&format!(
                    "nhentai 查詢發生非預期異常（已寫入 crash.log）：{}",
                    format_panic_payload(payload.as_ref())
                )),
            },
        );
    }

    pub(super) fn start_ehentai_search(&mut self) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        if self
            .win
            .upgrade()
            .is_some_and(|w| w.get_detail_is_fetching())
        {
            return;
        }
        let Ok(detail) = self.db.get_book_detail(book_id) else {
            return;
        };
        let (title, artists, lang_badge) = resolve_detail_search_inputs(&detail);
        let sha1 = detail.cover_sha1.clone();
        let pages = detail.page_count;
        let cover_path = (!detail.thumb_rel_path.trim().is_empty())
            .then(|| self.thumbs_dir.join(&detail.thumb_rel_path));
        let cfg = self.online_cfg();
        self.show_toast("正在透過 E-Hentai（封面雜湊＋視覺比對＋標題）查詢...");

        self.spawn_detail_fetch(
            "dv-eh-search",
            "無法啟動 E-Hentai 搜尋執行緒",
            move || {
                let cover_fp = cover_path.as_deref().and_then(CoverFingerprint::from_file);
                search_ehentai_candidates_with_cover(
                    &title,
                    &sha1,
                    pages,
                    &artists,
                    &lang_badge,
                    cover_fp.as_ref(),
                    &cfg,
                    None,
                )
            },
            move |ctrl, outcome| match outcome {
                Ok(Ok(list)) if !list.is_empty() => ctrl.present_candidates(book_id, list),
                Ok(Ok(_)) => ctrl.show_toast("E-Hentai 亦查無結果，可於設定新增其他第三方來源"),
                Ok(Err(e)) => ctrl.show_toast(&format!("E-Hentai 搜尋失敗：{e}")),
                Err(payload) => ctrl.show_toast(&format!(
                    "E-Hentai 搜尋發生非預期異常（已寫入 crash.log）：{}",
                    format_panic_payload(payload.as_ref())
                )),
            },
        );
    }

    pub(super) fn start_custom_sources_search(&mut self) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        if self
            .win
            .upgrade()
            .is_some_and(|w| w.get_detail_is_fetching())
        {
            return;
        }
        let Ok(detail) = self.db.get_book_detail(book_id) else {
            return;
        };
        let sources = self.db.list_custom_meta_sources().unwrap_or_default();
        if sources.is_empty() {
            self.show_toast("尚未新增第三方來源，請先於「設定」中新增");
            return;
        }
        let (title, artists, _) = resolve_detail_search_inputs(&detail);
        let sha1 = detail.cover_sha1.clone();
        let pages = detail.page_count;
        let cfg = self.online_cfg();

        self.spawn_detail_fetch(
            "dv-custom-search",
            "無法啟動第三方來源查詢執行緒",
            move || {
                let mut merged: Vec<FetchedMetadata> = Vec::new();
                let mut last_err = None;
                for src in sources.into_iter().filter(|s| s.enabled) {
                    match search_custom_source(&src, &title, &sha1, pages, &artists, &cfg) {
                        Ok(items) => merged.extend(items),
                        Err(e) => last_err = Some(e.to_string()),
                    }
                }
                merged.sort_by_key(|a| std::cmp::Reverse(a.confidence));
                merged.truncate(3);
                (merged, last_err)
            },
            move |ctrl, outcome| match outcome {
                Ok((merged, last_err)) => {
                    if !merged.is_empty() {
                        ctrl.present_candidates(book_id, merged);
                    } else if let Some(err) = last_err {
                        ctrl.show_toast(&format!("第三方來源查詢失敗：{err}"));
                    } else {
                        ctrl.show_toast("自訂第三方來源均查無匹配候選");
                    }
                }
                Err(payload) => ctrl.show_toast(&format!(
                    "第三方來源查詢發生非預期異常（已寫入 crash.log）：{}",
                    format_panic_payload(payload.as_ref())
                )),
            },
        );
    }

    fn present_candidates(&mut self, book_id: i64, list: Vec<FetchedMetadata>) {
        // Guard against stale async search results after switching books or entering Reader.
        if !self.is_viewing_detail_book(book_id) {
            return;
        }
        let ui_items: Vec<CandidateItem> = list
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let preview = m
                    .tags
                    .iter()
                    .take(8)
                    .map(|t| format!("{}:{}", t.namespace, t.name))
                    .collect::<Vec<_>>()
                    .join(", ");
                CandidateItem {
                    index: i as i32,
                    source_name: m.source_name.clone().into(),
                    confidence: m.confidence as i32,
                    title: m.title.clone().into(),
                    title_jp: m.title_jp.clone().into(),
                    page_count: m.page_count as i32,
                    source_url: m.source_url.clone().into(),
                    tag_preview: preview.into(),
                }
            })
            .collect();
        self.pending_candidates = list;
        self.pending_candidates_book_id = Some(book_id);
        if let Some(win) = self.win.upgrade() {
            win.set_detail_candidates(ModelRc::new(VecModel::from(ui_items)));
            win.set_detail_show_candidates(true);
        }
    }

    pub(super) fn apply_online_candidate(&mut self, index: usize) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        if self.pending_candidates_book_id != Some(book_id) {
            return;
        }
        let Some(meta) = self.pending_candidates.get(index).cloned() else {
            return;
        };
        if !self.persist_fetched_metadata(book_id, meta) {
            return;
        }
        self.pending_candidates.clear();
        self.pending_candidates_book_id = None;
        if let Some(win) = self.win.upgrade() {
            win.set_detail_show_candidates(false);
        }
        self.show_toast("已套用候選元數據與完整標籤");
    }

    fn persist_fetched_metadata(&mut self, book_id: i64, mut meta: FetchedMetadata) -> bool {
        if let Some(dict) = &self.translation_dict {
            apply_translation_dict(&mut meta.tags, dict);
        }
        let norm = normalize_title(&meta.title);
        let lang = (!meta.language_badge.is_empty()).then_some(meta.language_badge.as_str());
        if let Err(err) = self.db.apply_book_metadata(
            book_id,
            Some(&meta.title),
            Some(&meta.title_jp),
            Some(&norm),
            lang,
            Some(&meta.source_url),
            MetadataStatus::Tier2,
            &meta.tags,
            true,
        ) {
            self.show_toast(&format!("寫入元數據失敗：{err}"));
            return false;
        }
        if self.is_viewing_detail_book(book_id) {
            self.open_book_detail(book_id);
        }
        self.refresh_sidebar();
        self.refresh_library();
        true
    }
}
