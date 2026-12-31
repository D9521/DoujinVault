//! View B online metadata import, nhentai/E-Hentai/custom searches, inline re-search,
//! candidate picker presentation, and lazy tag hydration on apply.

use super::{
    AppController, CandidateSearchSource, format_panic_payload, resolve_detail_search_inputs,
    with_controller,
};
use crate::CandidateItem;
use doujinvault_core::metadata::apply_translation_dict;
use doujinvault_core::metadata::filename_parser::normalize_title;
use doujinvault_core::metadata::offline_db::{
    OfflineSearchRequest, extract_ehentai_gid, hydrate_offline_gallery_by_gid,
    search_offline_book_candidates,
};
use doujinvault_core::metadata::online_fetcher::{
    CoverFingerprint, FetchedMetadata, NhentaiSearchRequest, fetch_by_reference,
    search_by_cover_saucenao, search_custom_source, search_ehentai_by_keyword,
    search_ehentai_candidates_interactive, search_nhentai_by_keyword, search_nhentai_interactive,
};
use doujinvault_core::model::MetadataStatus;
use slint::{ModelRc, VecModel};

const UI_MAX_CANDIDATES: usize = 30;
const UI_PREHYDRATE_LIMIT: usize = 3;

impl AppController {
    fn is_viewing_detail_book(&self, book_id: i64) -> bool {
        self.detail_book_id == Some(book_id)
            && self.win.upgrade().is_some_and(|w| w.get_active_view() == 1)
    }

    fn is_detail_fetching(&self) -> bool {
        self.win
            .upgrade()
            .is_some_and(|w| w.get_detail_is_fetching())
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
        if self.is_detail_fetching() {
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
        if self.is_detail_fetching() {
            return;
        }
        let Ok(detail) = self.db.get_book_detail(book_id) else {
            return;
        };
        let inputs = resolve_detail_search_inputs(&detail);
        let suggested_kw = inputs.suggested_keyword.clone();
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
                let req = NhentaiSearchRequest {
                    title: &inputs.primary_title,
                    extra_titles: &inputs.extra_titles,
                    artists: &inputs.artists,
                    local_pages: pages,
                    local_lang: &inputs.lang_badge,
                    aliases: aliases.as_ref(),
                    local_cover: cover_fp.as_ref(),
                    hydrate_limit: UI_PREHYDRATE_LIMIT,
                    max_results: UI_MAX_CANDIDATES,
                };
                let mut list = search_nhentai_interactive(&req, &cfg, None)?;
                if list.is_empty()
                    && cfg.saucenao_api_key.is_some()
                    && let Some(ref cp) = cover_path
                    && let Ok(rescued) = search_by_cover_saucenao(
                        cp,
                        pages,
                        &inputs.lang_badge,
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
                Ok(Ok(list)) if !list.is_empty() => {
                    ctrl.present_candidates(
                        book_id,
                        list,
                        CandidateSearchSource::Nhentai,
                        &suggested_kw,
                    );
                }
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

    pub(super) fn start_offline_db_search(&mut self) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        if self.is_detail_fetching() {
            return;
        }
        let offline_path = std::path::PathBuf::from(self.settings.offline_db_path.trim());
        if !offline_path.is_file() {
            self.show_toast("請先於「設定 → 元數據與網路」指定有效的離線元資料庫");
            return;
        }
        let Ok(detail) = self.db.get_book_detail(book_id) else {
            return;
        };
        let inputs = resolve_detail_search_inputs(&detail);
        let suggested_kw = inputs.suggested_keyword.clone();
        let sha1 = detail.cover_sha1.clone();
        let pages = detail.page_count;
        let sidecar_path = self.offline_sidecar_path();
        let dict = self.translation_dict.clone();

        self.spawn_detail_fetch(
            "dv-offline-search",
            "無法啟動離線庫搜尋執行緒",
            move || {
                let req = OfflineSearchRequest {
                    title: &inputs.primary_title,
                    extra_titles: &inputs.extra_titles,
                    artists: &inputs.artists,
                    local_pages: pages,
                    local_lang: &inputs.lang_badge,
                    cover_sha1: &sha1,
                    max_results: 20,
                    prehydrate_limit: UI_PREHYDRATE_LIMIT,
                };
                search_offline_book_candidates(
                    &offline_path,
                    Some(&sidecar_path),
                    &req,
                    dict.as_deref(),
                    None,
                )
            },
            move |ctrl, outcome| match outcome {
                Ok(Ok(list)) if !list.is_empty() => {
                    ctrl.present_candidates(
                        book_id,
                        list,
                        CandidateSearchSource::OfflineDb,
                        &suggested_kw,
                    );
                }
                Ok(Ok(_)) => ctrl.show_toast("離線元資料庫查無匹配候選，可改用線上搜尋"),
                Ok(Err(e)) => ctrl.show_toast(&format!("離線庫搜尋失敗：{e}")),
                Err(payload) => ctrl.show_toast(&format!(
                    "離線庫搜尋發生非預期異常（已寫入 crash.log）：{}",
                    format_panic_payload(payload.as_ref())
                )),
            },
        );
    }

    pub(super) fn start_ehentai_search(&mut self) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        if self.is_detail_fetching() {
            return;
        }
        let Ok(detail) = self.db.get_book_detail(book_id) else {
            return;
        };
        let inputs = resolve_detail_search_inputs(&detail);
        let suggested_kw = inputs.suggested_keyword.clone();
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
                let req = NhentaiSearchRequest {
                    title: &inputs.primary_title,
                    extra_titles: &inputs.extra_titles,
                    artists: &inputs.artists,
                    local_pages: pages,
                    local_lang: &inputs.lang_badge,
                    aliases: None,
                    local_cover: cover_fp.as_ref(),
                    hydrate_limit: UI_PREHYDRATE_LIMIT,
                    max_results: 25,
                };
                search_ehentai_candidates_interactive(&req, &sha1, &cfg, None)
            },
            move |ctrl, outcome| match outcome {
                Ok(Ok(list)) if !list.is_empty() => {
                    ctrl.present_candidates(
                        book_id,
                        list,
                        CandidateSearchSource::EHentai,
                        &suggested_kw,
                    );
                }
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
        if self.is_detail_fetching() {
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
        let inputs = resolve_detail_search_inputs(&detail);
        let suggested_kw = inputs.suggested_keyword.clone();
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
                    match search_custom_source(
                        &src,
                        &inputs.primary_title,
                        &sha1,
                        pages,
                        &inputs.artists,
                        &cfg,
                    ) {
                        Ok(items) => merged.extend(items),
                        Err(e) => last_err = Some(e.to_string()),
                    }
                }
                merged.sort_by_key(|a| std::cmp::Reverse(a.confidence));
                merged.truncate(UI_MAX_CANDIDATES);
                (merged, last_err)
            },
            move |ctrl, outcome| match outcome {
                Ok((merged, last_err)) => {
                    if !merged.is_empty() {
                        ctrl.present_candidates(
                            book_id,
                            merged,
                            CandidateSearchSource::Custom,
                            &suggested_kw,
                        );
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

    /// Re-run candidate search directly from the editable keyword input inside the picker modal.
    pub(super) fn research_candidates_with_keyword(&mut self, raw_keyword: &str) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        if self.is_detail_fetching() {
            return;
        }
        let keyword = raw_keyword.trim().to_string();
        if keyword.is_empty() {
            self.show_toast("請輸入欲重新搜尋的關鍵字");
            return;
        }
        let Ok(detail) = self.db.get_book_detail(book_id) else {
            return;
        };
        let inputs = resolve_detail_search_inputs(&detail);
        let source = self.pending_candidates_source;
        let pages = detail.page_count;
        let sha1 = detail.cover_sha1.clone();
        let cover_path = (!detail.thumb_rel_path.trim().is_empty())
            .then(|| self.thumbs_dir.join(&detail.thumb_rel_path));
        let cfg = self.online_cfg();
        let aliases = self.db.learn_artist_aliases().ok();
        let offline_path = std::path::PathBuf::from(self.settings.offline_db_path.trim());
        let sidecar_path = self.offline_sidecar_path();
        let dict = self.translation_dict.clone();
        let custom_sources = if source == CandidateSearchSource::Custom {
            self.db.list_custom_meta_sources().unwrap_or_default()
        } else {
            Vec::new()
        };
        let kw_for_ui = keyword.clone();

        self.spawn_detail_fetch(
            "dv-candidate-research",
            "無法啟動重新搜尋執行緒",
            move || {
                let cover_fp = cover_path.as_deref().and_then(CoverFingerprint::from_file);
                let mut extra_titles = vec![inputs.primary_title.clone()];
                extra_titles.extend(inputs.extra_titles);
                let req = NhentaiSearchRequest {
                    title: &keyword,
                    extra_titles: &extra_titles,
                    artists: &inputs.artists,
                    local_pages: pages,
                    local_lang: &inputs.lang_badge,
                    aliases: aliases.as_ref(),
                    local_cover: cover_fp.as_ref(),
                    hydrate_limit: UI_PREHYDRATE_LIMIT,
                    max_results: UI_MAX_CANDIDATES,
                };
                match source {
                    CandidateSearchSource::Nhentai => {
                        search_nhentai_by_keyword(&keyword, &req, &cfg, None)
                    }
                    CandidateSearchSource::EHentai => {
                        search_ehentai_by_keyword(&keyword, &req, &cfg, None)
                    }
                    CandidateSearchSource::OfflineDb => {
                        let off_req = OfflineSearchRequest {
                            title: &keyword,
                            extra_titles: &extra_titles,
                            artists: &inputs.artists,
                            local_pages: pages,
                            local_lang: &inputs.lang_badge,
                            cover_sha1: "",
                            max_results: 20,
                            prehydrate_limit: UI_PREHYDRATE_LIMIT,
                        };
                        search_offline_book_candidates(
                            &offline_path,
                            Some(&sidecar_path),
                            &off_req,
                            dict.as_deref(),
                            None,
                        )
                    }
                    CandidateSearchSource::Custom => {
                        let mut merged = Vec::new();
                        for src in custom_sources.into_iter().filter(|s| s.enabled) {
                            if let Ok(items) = search_custom_source(
                                &src,
                                &keyword,
                                &sha1,
                                pages,
                                &inputs.artists,
                                &cfg,
                            ) {
                                merged.extend(items);
                            }
                        }
                        merged.sort_by_key(|a| std::cmp::Reverse(a.confidence));
                        merged.truncate(UI_MAX_CANDIDATES);
                        Ok(merged)
                    }
                }
            },
            move |ctrl, outcome| match outcome {
                Ok(Ok(list)) if !list.is_empty() => {
                    ctrl.present_candidates(book_id, list, source, &kw_for_ui);
                }
                Ok(Ok(_)) => {
                    ctrl.show_toast("使用該關鍵字查無候選，請微調關鍵字再試一次");
                }
                Ok(Err(e)) => ctrl.show_toast(&format!("重新搜尋失敗：{e}")),
                Err(payload) => ctrl.show_toast(&format!(
                    "重新搜尋發生非預期異常（已寫入 crash.log）：{}",
                    format_panic_payload(payload.as_ref())
                )),
            },
        );
    }

    fn present_candidates(
        &mut self,
        book_id: i64,
        list: Vec<FetchedMetadata>,
        source: CandidateSearchSource,
        suggested_keyword: &str,
    ) {
        // Guard against stale async search results after switching books or entering Reader.
        if !self.is_viewing_detail_book(book_id) {
            return;
        }
        let ui_items: Vec<CandidateItem> = list
            .iter()
            .enumerate()
            .map(|(i, m)| {
                let tags_hydrated = if source == CandidateSearchSource::OfflineDb {
                    !m.tags.is_empty()
                } else {
                    !m.needs_tag_hydration()
                };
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
                    language_badge: m.language_badge.clone().into(),
                    visual_verified: m.visual_verified,
                    tags_hydrated,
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
        self.pending_candidates_source = source;
        if let Some(win) = self.win.upgrade() {
            win.set_detail_candidates(ModelRc::new(VecModel::from(ui_items)));
            win.set_detail_candidates_expanded(false);
            win.set_detail_candidate_search_query(suggested_keyword.into());
            win.set_detail_candidate_source_label(source.label().into());
            win.set_detail_show_candidates(true);
        }
    }

    pub(super) fn apply_online_candidate(&mut self, index: usize) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        if self.pending_candidates_book_id != Some(book_id) || self.is_detail_fetching() {
            return;
        }
        let Some(meta) = self.pending_candidates.get(index).cloned() else {
            return;
        };

        if self.pending_candidates_source == CandidateSearchSource::OfflineDb {
            self.apply_offline_candidate(book_id, meta);
            return;
        }

        // Lazy hydration: candidates #4+ skip upfront `/api/v2/galleries/{id}` calls to avoid
        // rate-limiting; fetch full tags on demand right before persisting when the user picks one.
        if meta.needs_tag_hydration() {
            let url = meta.source_url.clone();
            let cfg = self.online_cfg();
            self.show_toast("正在自動補抓該候選的完整標籤...");
            self.spawn_detail_fetch(
                "dv-nh-hydrate",
                "無法啟動標籤補抓執行緒",
                move || fetch_by_reference(&url, &cfg),
                move |ctrl, outcome| match outcome {
                    Ok(Ok(mut full)) => {
                        full.visual_verified = meta.visual_verified;
                        full.confidence = full.confidence.max(meta.confidence);
                        ctrl.finish_apply_candidate(book_id, full, "已補抓完整標籤並套用元數據");
                    }
                    Ok(Err(e)) => ctrl.show_toast(&format!("補抓完整標籤失敗：{e}")),
                    Err(payload) => ctrl.show_toast(&format!(
                        "補抓標籤發生非預期異常（已寫入 crash.log）：{}",
                        format_panic_payload(payload.as_ref())
                    )),
                },
            );
            return;
        }

        self.finish_apply_candidate(book_id, meta, "已套用候選元數據與完整標籤");
    }

    fn apply_offline_candidate(&mut self, book_id: i64, meta: FetchedMetadata) {
        if !meta.tags.is_empty() {
            self.finish_apply_candidate_with_status(
                book_id,
                meta,
                MetadataStatus::Tier1,
                "已套用離線元數據與完整標籤",
            );
            return;
        }
        let Some(gid) = extract_ehentai_gid(&meta.source_url) else {
            self.finish_apply_candidate_with_status(
                book_id,
                meta,
                MetadataStatus::Tier1,
                "已套用離線元數據",
            );
            return;
        };
        let offline_path = std::path::PathBuf::from(self.settings.offline_db_path.trim());
        let dict = self.translation_dict.clone();
        self.spawn_detail_fetch(
            "dv-offline-hydrate",
            "無法啟動離線標籤讀取執行緒",
            move || hydrate_offline_gallery_by_gid(&offline_path, gid, dict.as_deref()),
            move |ctrl, outcome| match outcome {
                Ok(Ok(Some(mut full))) => {
                    full.visual_verified = meta.visual_verified;
                    full.confidence = full.confidence.max(meta.confidence);
                    ctrl.finish_apply_candidate_with_status(
                        book_id,
                        full,
                        MetadataStatus::Tier1,
                        "已從離線庫讀取完整標籤並套用",
                    );
                }
                Ok(Ok(None)) => {
                    ctrl.finish_apply_candidate_with_status(
                        book_id,
                        meta,
                        MetadataStatus::Tier1,
                        "已套用離線元數據",
                    );
                }
                Ok(Err(e)) => ctrl.show_toast(&format!("讀取離線完整標籤失敗：{e}")),
                Err(payload) => ctrl.show_toast(&format!(
                    "讀取離線標籤發生非預期異常（已寫入 crash.log）：{}",
                    format_panic_payload(payload.as_ref())
                )),
            },
        );
    }

    fn finish_apply_candidate(&mut self, book_id: i64, meta: FetchedMetadata, toast_msg: &str) {
        self.finish_apply_candidate_with_status(book_id, meta, MetadataStatus::Tier2, toast_msg);
    }

    fn finish_apply_candidate_with_status(
        &mut self,
        book_id: i64,
        meta: FetchedMetadata,
        status: MetadataStatus,
        toast_msg: &str,
    ) {
        if !self.persist_fetched_metadata_with_status(book_id, meta, status) {
            return;
        }
        self.pending_candidates.clear();
        self.pending_candidates_book_id = None;
        if let Some(win) = self.win.upgrade() {
            win.set_detail_show_candidates(false);
            win.set_detail_candidates_expanded(false);
        }
        self.show_toast(toast_msg);
    }

    fn persist_fetched_metadata(&mut self, book_id: i64, meta: FetchedMetadata) -> bool {
        self.persist_fetched_metadata_with_status(book_id, meta, MetadataStatus::Tier2)
    }

    fn persist_fetched_metadata_with_status(
        &mut self,
        book_id: i64,
        mut meta: FetchedMetadata,
        status: MetadataStatus,
    ) -> bool {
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
            status,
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
