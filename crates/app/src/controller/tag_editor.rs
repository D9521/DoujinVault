//! View B manual visual metadata and tag editor logic.

use super::AppController;
use crate::MainWindow;
use crate::ui_helpers::{build_editor_suggestion_rows, build_editor_tag_groups};
use doujinvault_core::metadata::apply_translation_dict;
use doujinvault_core::metadata::editor::{
    build_tag_suggestions, extract_draft_from_filename, format_tags_for_batch_text,
    language_badge_to_choice_index, parse_tag_entries, resolve_language_badge_choice,
};
use doujinvault_core::metadata::filename_parser::normalize_title;
use doujinvault_core::model::{MetadataStatus, TagInput, TagNamespace};
use slint::{ModelRc, VecModel};

impl AppController {
    pub(super) fn open_manual_tag_editor(&mut self) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        let Ok(detail) = self.db.get_book_detail(book_id) else {
            return;
        };
        let mut draft_tags: Vec<TagInput> = detail
            .tags
            .iter()
            .map(|t| TagInput {
                namespace: t.namespace,
                name: t.name.clone(),
                name_zh: (!t.name_zh.is_empty()).then(|| t.name_zh.clone()),
            })
            .collect();
        if let Some(dict) = &self.translation_dict {
            apply_translation_dict(&mut draft_tags, dict);
        }
        self.editor_tags = draft_tags;
        self.editor_ns = TagNamespace::Female;
        self.editor_tag_query.clear();
        self.editor_raw_filename = detail.raw_filename.clone();

        let lang_idx = language_badge_to_choice_index(&detail.language_badge, &self.editor_tags);
        let batch_text = format_tags_for_batch_text(&self.editor_tags);

        if let Some(win) = self.win.upgrade() {
            win.set_detail_manual_title(detail.title.into());
            win.set_detail_manual_title_jp(detail.title_jp.into());
            win.set_detail_manual_source_url(detail.source_url.into());
            win.set_detail_manual_lang_badge_index(lang_idx);
            win.set_detail_manual_selected_ns_index(self.editor_ns.to_editor_index());
            win.set_detail_manual_tag_input(slint::SharedString::new());
            win.set_detail_manual_batch_mode(false);
            win.set_detail_manual_tags(batch_text.into());
            self.sync_editor_chips_and_suggestions(&win);
            win.set_detail_manual_editor_dirty(false);
            win.set_detail_show_manual_editor(true);
        }
    }

    fn sync_editor_chips_and_suggestions(&self, win: &MainWindow) {
        let groups = build_editor_tag_groups(&self.editor_tags);
        win.set_detail_manual_tag_count(self.editor_tags.len() as i32);
        win.set_detail_manual_editor_tag_groups(ModelRc::new(VecModel::from(groups)));

        let query = self.editor_tag_query.trim();
        let db_matches = if query.is_empty() {
            self.db
                .list_popular_tags(Some(self.editor_ns), 16)
                .unwrap_or_default()
        } else {
            self.db.autocomplete_tags(query, 24).unwrap_or_default()
        };
        let suggestions = build_tag_suggestions(
            self.editor_ns,
            query,
            &self.editor_tags,
            &db_matches,
            self.translation_dict.as_deref(),
            12,
        );
        let sug_rows = build_editor_suggestion_rows(&suggestions, self.editor_ns);
        win.set_detail_manual_suggestion_rows(ModelRc::new(VecModel::from(sug_rows)));
    }

    pub(super) fn editor_select_namespace(&mut self, ns_idx: i32) {
        self.editor_ns = TagNamespace::from_editor_index(ns_idx);
        if let Some(win) = self.win.upgrade() {
            self.sync_editor_chips_and_suggestions(&win);
        }
    }

    pub(super) fn editor_on_tag_input_changed(&mut self, text: &str) {
        self.editor_tag_query = text.to_string();
        if let Some(win) = self.win.upgrade() {
            self.sync_editor_chips_and_suggestions(&win);
        }
    }

    fn editor_push_unique_tags(&mut self, mut incoming: Vec<TagInput>) -> usize {
        if let Some(dict) = &self.translation_dict {
            apply_translation_dict(&mut incoming, dict);
        }
        let mut added = 0usize;
        for tag in incoming {
            let exists = self
                .editor_tags
                .iter()
                .any(|t| t.namespace == tag.namespace && t.name == tag.name);
            if !exists {
                self.editor_tags.push(tag);
                added += 1;
            }
        }
        added
    }

    pub(super) fn editor_add_tags_from_input(&mut self, raw: &str) {
        let parsed = parse_tag_entries(raw, self.editor_ns, self.translation_dict.as_deref());
        if parsed.is_empty() {
            return;
        }
        let added = self.editor_push_unique_tags(parsed);
        self.editor_tag_query.clear();
        if let Some(win) = self.win.upgrade() {
            win.set_detail_manual_tag_input(slint::SharedString::new());
            win.set_detail_manual_tags(format_tags_for_batch_text(&self.editor_tags).into());
            self.sync_editor_chips_and_suggestions(&win);
        }
        if added == 0 {
            self.show_toast("輸入的標籤已存在，無需重複加入");
        }
    }

    pub(super) fn editor_pick_suggestion(&mut self, ns_str: &str, name: &str) {
        let ns = TagNamespace::from_str_loose(ns_str).unwrap_or(self.editor_ns);
        let parsed = parse_tag_entries(name, ns, self.translation_dict.as_deref());
        let _ = self.editor_push_unique_tags(parsed);
        self.editor_tag_query.clear();
        if let Some(win) = self.win.upgrade() {
            win.set_detail_manual_tag_input(slint::SharedString::new());
            win.set_detail_manual_tags(format_tags_for_batch_text(&self.editor_tags).into());
            self.sync_editor_chips_and_suggestions(&win);
        }
    }

    pub(super) fn editor_remove_tag(&mut self, ns_str: &str, name: &str) {
        let ns = TagNamespace::from_str_loose(ns_str).unwrap_or(TagNamespace::Other);
        let target = name.trim().to_ascii_lowercase();
        self.editor_tags
            .retain(|t| !(t.namespace == ns && t.name == target));
        if let Some(win) = self.win.upgrade() {
            win.set_detail_manual_tags(format_tags_for_batch_text(&self.editor_tags).into());
            self.sync_editor_chips_and_suggestions(&win);
        }
    }

    pub(super) fn editor_toggle_batch_mode(&mut self, to_batch: bool, batch_text: &str) {
        if !to_batch {
            self.editor_tags = parse_tag_entries(
                batch_text,
                TagNamespace::Other,
                self.translation_dict.as_deref(),
            );
        }
        if let Some(win) = self.win.upgrade() {
            win.set_detail_manual_batch_mode(to_batch);
            win.set_detail_manual_tags(format_tags_for_batch_text(&self.editor_tags).into());
            self.sync_editor_chips_and_suggestions(&win);
        }
    }

    pub(super) fn editor_parse_from_filename(&mut self) {
        if self.editor_raw_filename.trim().is_empty() {
            self.show_toast("此作品沒有可供解析的原始檔名");
            return;
        }
        let (parsed_title, parsed_tags, parsed_lang) = extract_draft_from_filename(
            &self.editor_raw_filename,
            self.translation_dict.as_deref(),
        );
        let added = self.editor_push_unique_tags(parsed_tags);
        if let Some(win) = self.win.upgrade() {
            if !parsed_title.trim().is_empty() {
                win.set_detail_manual_title(parsed_title.into());
            }
            if !parsed_lang.is_empty() {
                win.set_detail_manual_lang_badge_index(language_badge_to_choice_index(
                    &parsed_lang,
                    &self.editor_tags,
                ));
            }
            win.set_detail_manual_tags(format_tags_for_batch_text(&self.editor_tags).into());
            self.sync_editor_chips_and_suggestions(&win);
        }
        self.show_toast(&format!("已從檔名解析標題並補齊 {added} 個標籤"));
    }

    pub(super) fn save_manual_metadata(
        &mut self,
        title: &str,
        title_jp: &str,
        source_url: &str,
        lang_badge_index: i32,
        batch_mode: bool,
        batch_text: &str,
    ) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        let trimmed_title = title.trim();
        if trimmed_title.is_empty() {
            self.show_toast("主標題不可為空");
            return;
        }

        let final_tags = self.collect_final_editor_tags(batch_mode, batch_text);
        let norm = normalize_title(trimmed_title);
        let lang_badge = resolve_language_badge_choice(lang_badge_index, &final_tags);
        if let Err(err) = self.db.apply_book_metadata(
            book_id,
            Some(trimmed_title),
            Some(title_jp.trim()),
            Some(&norm),
            Some(&lang_badge),
            Some(source_url.trim()),
            MetadataStatus::Manual,
            &final_tags,
            true,
        ) {
            self.show_toast(&format!("儲存作品元數據失敗：{err}"));
            return;
        }
        if let Some(win) = self.win.upgrade() {
            win.set_detail_show_manual_editor(false);
        }
        self.open_book_detail(book_id);
        self.refresh_sidebar();
        self.refresh_library();
        self.show_toast("已儲存作品元數據與標籤");
    }

    fn collect_final_editor_tags(&self, batch_mode: bool, batch_text: &str) -> Vec<TagInput> {
        if batch_mode {
            return parse_tag_entries(
                batch_text,
                TagNamespace::Other,
                self.translation_dict.as_deref(),
            );
        }
        let mut tags = self.editor_tags.clone();
        if self.editor_tag_query.trim().is_empty() {
            return tags;
        }
        let extra = parse_tag_entries(
            &self.editor_tag_query,
            self.editor_ns,
            self.translation_dict.as_deref(),
        );
        for tag in extra {
            if !tags
                .iter()
                .any(|e| e.namespace == tag.namespace && e.name == tag.name)
            {
                tags.push(tag);
            }
        }
        tags
    }
}
