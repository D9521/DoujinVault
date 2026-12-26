//! View A (Library) and View D (Taxonomy Directory) controller logic.

use super::{AppController, with_controller};
use crate::ui_helpers::{build_taxonomy_rows, format_tag_token, tag_to_chip};
use crate::{AutocompleteItem, CollectionItem, TagChipData};
use doujinvault_core::cache::compute_grid_thumb_decode_width;
use doujinvault_core::db::query::SearchQuery;
use doujinvault_core::model::{
    CardDensity, LibraryScope, SortOrder, TagNamespace, TaxonomyCategory, TaxonomySort,
};
use slint::{ModelRc, VecModel};
use std::time::Duration;

impl AppController {
    pub(super) fn apply_grid_layout(&mut self, grid_width: i32) {
        let usable = (grid_width - 28).max(600);
        self.last_grid_width = grid_width.max(640);
        let divisor = self.settings.card_density.target_card_width();
        let (min_cols, max_cols) = match self.settings.card_density {
            CardDensity::Compact => (5, 7),
            CardDensity::Standard => (4, 7),
            CardDensity::Spacious => (3, 6),
        };
        let cols = (usable / divisor).clamp(min_cols, max_cols) as usize;
        let spacing_total = (cols.saturating_sub(1) as i32) * 14;
        let card_logical_w = ((usable - spacing_total) / (cols as i32)).max(140) as u32;
        let dpi = self.window_scale_factor();
        let decode_w = compute_grid_thumb_decode_width(card_logical_w, dpi);

        self.grid_model.set_columns(cols);
        self.grid_model.set_decode_width(decode_w);
        if let Some(win) = self.win.upgrade() {
            win.set_grid_columns(cols as i32);
        }
    }

    pub(super) fn refresh_sidebar(&self) {
        let Some(win) = self.win.upgrade() else {
            return;
        };
        if let Ok(stats) = self.db.get_stats() {
            win.set_total_books(stats.total_books as i32);
            win.set_recent_books(stats.recent_books as i32);
            win.set_unmatched_books(stats.unmatched_books as i32);
            win.set_pending_unmatched_books(stats.pending_unmatched_books as i32);
            win.set_not_found_books(stats.not_found_books as i32);
        }
        if let Ok(cols) = self.db.list_collections() {
            let ui_cols: Vec<CollectionItem> = cols
                .into_iter()
                .map(|c| CollectionItem {
                    id: c.id as i32,
                    name: c.name.into(),
                    count: c.book_count as i32,
                    contains_book: false,
                })
                .collect();
            win.set_collections(ModelRc::new(VecModel::from(ui_cols)));
        }

        if let Ok(langs) = self.db.list_popular_tags(Some(TagNamespace::Language), 5) {
            let chips: Vec<TagChipData> = langs
                .iter()
                .filter(|t| t.name != "translated")
                .map(tag_to_chip)
                .collect();
            win.set_popular_languages(ModelRc::new(VecModel::from(chips)));
        }
        if let Ok(parodies) = self.db.list_popular_tags(Some(TagNamespace::Parody), 6) {
            let chips: Vec<TagChipData> = parodies.iter().map(tag_to_chip).collect();
            win.set_popular_parodies(ModelRc::new(VecModel::from(chips)));
        }
        if let Ok(artists) = self.db.list_popular_tags(Some(TagNamespace::Artist), 6) {
            let chips: Vec<TagChipData> = artists.iter().map(tag_to_chip).collect();
            win.set_popular_artists(ModelRc::new(VecModel::from(chips)));
        }
    }

    pub(super) fn refresh_library(&self) {
        let query = SearchQuery::parse(&self.search_text, self.scope, self.sort);
        match self.db.query_books(&query, 50_000, 0) {
            Ok((books, total)) => {
                self.grid_model.set_books(books);
                if let Some(win) = self.win.upgrade() {
                    win.set_filtered_count(total as i32);
                }
            }
            Err(e) => self.show_toast(&format!("查詢失敗：{e}")),
        }
    }

    pub(super) fn open_taxonomy(&mut self, category: TaxonomyCategory) {
        self.release_detail_resources();
        self.taxonomy_category = category;
        self.taxonomy_filter.clear();
        if let Some(win) = self.win.upgrade() {
            win.set_taxonomy_filter(slint::SharedString::new());
            win.set_active_view(3);
            win.invoke_focus_main_keys();
        }
        self.refresh_taxonomy_view();
    }

    pub(super) fn refresh_taxonomy_view(&self) {
        let Some(win) = self.win.upgrade() else {
            return;
        };
        win.set_taxonomy_category(self.taxonomy_category.to_index());
        win.set_taxonomy_sort(match self.taxonomy_sort {
            TaxonomySort::Popular => 0,
            TaxonomySort::Alpha => 1,
        });
        match self.db.list_taxonomy_tags(
            self.taxonomy_category,
            &self.taxonomy_filter,
            self.taxonomy_sort,
            800,
        ) {
            Ok(tags) => {
                win.set_taxonomy_total(tags.len() as i32);
                let rows = build_taxonomy_rows(&tags);
                win.set_taxonomy_rows(ModelRc::new(VecModel::from(rows)));
            }
            Err(e) => self.show_toast(&format!("讀取標籤分類失敗：{e}")),
        }
    }

    pub(super) fn on_search_edited(&mut self, text: &str) {
        self.search_text = text.to_string();
        let last_tok = text.split_whitespace().last().unwrap_or("");
        let clean = last_tok.trim_start_matches('-');
        let Some(win) = self.win.upgrade() else {
            return;
        };

        if clean.is_empty() {
            win.set_autocomplete_items(ModelRc::new(VecModel::<AutocompleteItem>::default()));
            self.search_debounce_timer.stop();
            self.refresh_library();
            return;
        }

        self.search_debounce_timer.start(
            slint::TimerMode::SingleShot,
            Duration::from_millis(180),
            || {
                with_controller(|ctrl| ctrl.refresh_library());
            },
        );

        if let Ok(tags) = self.db.autocomplete_tags(clean, 8) {
            let items: Vec<AutocompleteItem> = tags
                .into_iter()
                .map(|t| {
                    let display = if t.name_zh.is_empty() {
                        t.name.clone()
                    } else {
                        format!("{} ({})", t.name_zh, t.name)
                    };
                    let token = format_tag_token(t.namespace.as_str(), &t.name);
                    AutocompleteItem {
                        namespace: t.namespace.as_str().into(),
                        name: t.name.into(),
                        display_label: display.into(),
                        query_token: token.into(),
                        count: t.book_count as i32,
                    }
                })
                .collect();
            win.set_autocomplete_items(ModelRc::new(VecModel::from(items)));
        }
    }

    pub(super) fn apply_autocomplete_token(&mut self, token: &str) {
        let mut parts: Vec<String> = self
            .search_text
            .split_whitespace()
            .map(ToString::to_string)
            .collect();
        if let Some(last) = parts.last_mut() {
            let prefix = if last.starts_with('-') { "-" } else { "" };
            *last = format!("{prefix}{token}");
        } else {
            parts.push(token.to_string());
        }
        self.search_text = format!("{} ", parts.join(" "));
        if let Some(win) = self.win.upgrade() {
            win.set_search_text(self.search_text.clone().into());
            win.set_autocomplete_items(ModelRc::new(VecModel::<AutocompleteItem>::default()));
        }
        self.refresh_library();
    }

    pub(super) fn set_sort_order(&mut self, idx: i32) {
        self.sort = SortOrder::from_index(idx);
        if let Some(win) = self.win.upgrade() {
            win.set_sort_order(idx.clamp(0, 4));
        }
        self.refresh_library();
    }

    pub(super) fn reset_to_home(&mut self) {
        self.release_detail_resources();
        self.search_debounce_timer.stop();
        self.search_text.clear();
        self.scope = LibraryScope::All;
        if let Some(win) = self.win.upgrade() {
            win.set_search_text(slint::SharedString::new());
            win.set_autocomplete_items(ModelRc::new(VecModel::<AutocompleteItem>::default()));
            win.set_active_scope(0);
            win.set_active_collection_id(-1);
        }
        self.refresh_library();
    }

    pub(super) fn set_scope(&mut self, scope_kind: i32, col_id: i64) {
        self.release_detail_resources();
        self.scope = match scope_kind {
            1 => LibraryScope::RecentRead,
            2 => LibraryScope::UnmatchedMeta,
            3 => LibraryScope::Collection(col_id),
            4 => LibraryScope::NotFoundOnNhentai,
            _ => LibraryScope::All,
        };
        if let Some(win) = self.win.upgrade() {
            win.set_active_scope(scope_kind);
            win.set_active_collection_id(col_id as i32);
        }
        self.refresh_library();
    }

    pub(super) fn toggle_favorite(&mut self, book_id: i64) {
        match self.db.toggle_default_favorite(book_id) {
            Ok(is_fav) => {
                self.grid_model.update_favorite(book_id, is_fav);
                self.refresh_sidebar();
            }
            Err(e) => self.show_toast(&format!("收藏操作失敗：{e}")),
        }
    }

    pub(super) fn apply_tag_filter(&mut self, ns: &str, name: &str, mode: i32) {
        let token = format_tag_token(ns, name);
        let existing = self.search_text.trim();
        self.search_text = match mode {
            1 if !existing.is_empty() => format!("{existing} {token}"),
            1 => token,
            2 if !existing.is_empty() => format!("{existing} -{token}"),
            2 => format!("-{token}"),
            _ => token,
        };

        self.scope = LibraryScope::All;
        self.close_detail_to_library();
        if let Some(win) = self.win.upgrade() {
            win.set_active_scope(0);
            win.set_search_text(self.search_text.clone().into());
        }
        self.refresh_library();
    }
}
