//! View B (Book Detail) controller logic: cover/page-thumb setup, collections, rating, copy helpers.

use super::AppController;
use crate::CollectionItem;
use crate::models::decoded_to_slint_image;
use crate::ui_helpers::{
    build_collection_rows, build_grouped_tags, format_bytes, format_unix_date,
};
use crate::win_platform;
use crate::workers::{DetailThumbRequest, read_bounded_thumb_bytes};
use doujinvault_core::archive::PagePayload;
use doujinvault_core::cache::{
    compute_detail_cover_width, compute_detail_page_thumb_width, decode_and_prescale,
};
use doujinvault_core::metadata::online_fetcher::extract_nhentai_id;
use doujinvault_core::model::{BookDetail, TagNamespace, TitleDisplayMode};
use slint::{Image, ModelRc, VecModel};
use std::path::PathBuf;

struct DetailWindowPayload {
    book_id: i64,
    detail: BookDetail,
    primary_title: String,
    secondary_title: String,
    prev_id: Option<i64>,
    next_id: Option<i64>,
    cover_img: Image,
}

impl AppController {
    pub(super) fn open_book_detail(&mut self, book_id: i64) {
        let Ok(detail) = self.db.get_book_detail(book_id) else {
            self.show_toast("找不到該本子的詳細資料");
            return;
        };

        self.detail_book_id = Some(book_id);
        self.detail_file_path = Some(PathBuf::from(&detail.file_path));
        self.pending_candidates.clear();
        self.pending_candidates_book_id = None;

        let (primary_title, secondary_title) = if self.settings.title_display_mode
            == TitleDisplayMode::PreferJapanese
            && !detail.title_jp.trim().is_empty()
        {
            (detail.title_jp.clone(), detail.title.clone())
        } else {
            (detail.title.clone(), detail.title_jp.clone())
        };
        self.detail_title = primary_title.clone();
        self.detail_source_url = detail.source_url.clone();

        let (prev_id, next_id) = self.grid_model.adjacent_book_ids(book_id);
        self.detail_prev_book_id = prev_id;
        self.detail_next_book_id = next_id;
        self.detail_gen = self.detail_gen.wrapping_add(1);
        let cur_gen = self.detail_gen;

        let dpi = self.window_scale_factor();
        let page_thumb_w = compute_detail_page_thumb_width(
            ((self.last_grid_width.max(960) - 40) / 6).max(140) as u32,
            dpi,
        );
        let _ = self.detail_thumb_tx.send(DetailThumbRequest::OpenBook {
            book_gen: cur_gen,
            path: PathBuf::from(&detail.file_path),
        });
        self.detail_thumb_model.set_decode_width(page_thumb_w);
        self.detail_thumb_model
            .reset(detail.page_count as usize, cur_gen);

        let target_cover_w = compute_detail_cover_width(248, dpi);
        let (cover_img, needs_hidpi_cover) =
            self.load_cover_image(book_id, &detail.thumb_rel_path, target_cover_w);
        if needs_hidpi_cover {
            let _ = self
                .detail_thumb_tx
                .try_send(DetailThumbRequest::DecodeCover {
                    book_gen: cur_gen,
                    target_width: target_cover_w,
                });
        }

        self.populate_detail_window(DetailWindowPayload {
            book_id,
            detail,
            primary_title,
            secondary_title,
            prev_id,
            next_id,
            cover_img,
        });
    }

    fn populate_detail_window(&self, payload: DetailWindowPayload) {
        let DetailWindowPayload {
            book_id,
            detail,
            primary_title,
            secondary_title,
            prev_id,
            next_id,
            cover_img,
        } = payload;
        let Some(win) = self.win.upgrade() else {
            return;
        };
        let tag_groups = build_grouped_tags(&detail.tags);
        let has_content_tags = detail.tags.iter().any(|t| {
            matches!(
                t.namespace,
                TagNamespace::Female | TagNamespace::Male | TagNamespace::Mixed
            )
        });
        let gallery_id_badge = extract_nhentai_id(&detail.source_url)
            .map(|id| format!("#{id}"))
            .unwrap_or_default();
        let custom_source_count = self
            .db
            .list_custom_meta_sources()
            .map(|v| v.len())
            .unwrap_or(0);
        let collection_rows = self.build_detail_collection_rows(&detail.collection_ids);
        let artists_copy_text: String = detail
            .tags
            .iter()
            .filter(|t| matches!(t.namespace, TagNamespace::Artist | TagNamespace::Group))
            .map(|t| t.name.as_str())
            .collect::<Vec<_>>()
            .join(" / ");

        win.set_detail_book_id(book_id as i32);
        win.set_detail_title(primary_title.into());
        win.set_detail_title_jp(secondary_title.into());
        win.set_detail_gallery_id(gallery_id_badge.into());
        win.set_detail_source_url(detail.source_url.into());
        win.set_detail_raw_filename(detail.raw_filename.into());
        win.set_detail_file_path(detail.file_path.into());
        win.set_detail_cover_sha1(detail.cover_sha1.into());
        win.set_detail_artists_copy_text(artists_copy_text.into());
        win.set_detail_format_badge(detail.file_format.display_badge().into());
        win.set_detail_file_size(format_bytes(detail.file_size).into());
        win.set_detail_imported_date(format_unix_date(detail.imported_at).into());
        win.set_detail_page_count(detail.page_count as i32);
        win.set_detail_last_read_page(detail.last_read_page as i32);
        win.set_detail_rating(detail.rating as i32);
        win.set_detail_nh_not_found(detail.nh_not_found);
        win.set_detail_has_content_tags(has_content_tags);
        win.set_detail_custom_source_count(custom_source_count as i32);
        win.set_detail_has_prev_book(prev_id.is_some());
        win.set_detail_has_next_book(next_id.is_some());
        win.set_detail_cover(cover_img);
        win.set_detail_tag_groups(ModelRc::new(VecModel::from(tag_groups)));
        win.set_detail_collection_rows(ModelRc::new(VecModel::from(collection_rows)));
        win.set_detail_url_input(slint::SharedString::new());
        win.set_detail_show_candidates(false);
        win.set_detail_show_manual_editor(false);
        win.set_active_view(1);
        win.invoke_focus_main_keys();
    }

    fn build_detail_collection_rows(&self, member_ids: &[i64]) -> Vec<crate::CollectionRowData> {
        let collections: Vec<CollectionItem> = self
            .db
            .list_collections()
            .unwrap_or_default()
            .into_iter()
            .map(|c| CollectionItem {
                id: c.id as i32,
                name: c.name.into(),
                count: c.book_count as i32,
                contains_book: member_ids.contains(&c.id),
            })
            .collect();
        build_collection_rows(collections)
    }

    pub(super) fn refresh_detail_source_count(&self) {
        if let Some(win) = self.win.upgrade() {
            let count = self
                .db
                .list_custom_meta_sources()
                .map(|v| v.len())
                .unwrap_or(0);
            win.set_detail_custom_source_count(count as i32);
        }
    }

    /// Release detail-view archive handle, decoded page thumbnails, and stale candidates.
    pub(super) fn release_detail_resources(&mut self) {
        self.detail_gen = self.detail_gen.wrapping_add(1);
        self.detail_thumb_model.clear();
        self.pending_candidates.clear();
        self.pending_candidates_book_id = None;
        let _ = self.detail_thumb_tx.try_send(DetailThumbRequest::CloseBook);
        if let Some(win) = self.win.upgrade() {
            win.set_detail_cover(Image::default());
            win.set_detail_show_candidates(false);
        }
    }

    pub(super) fn close_detail_to_library(&mut self) {
        self.release_detail_resources();
        if let Some(win) = self.win.upgrade() {
            win.set_active_view(0);
        }
    }

    pub(super) fn set_detail_rating(&mut self, rating: u8) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        if let Err(err) = self.db.set_book_rating(book_id, rating) {
            self.show_toast(&format!("更新評分失敗：{err}"));
            return;
        }
        if let Some(win) = self.win.upgrade() {
            win.set_detail_rating(rating as i32);
        }
        self.grid_model.update_rating(book_id, rating);
    }

    pub(super) fn toggle_detail_collection(&mut self, col_id: i64) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        let Ok(detail) = self.db.get_book_detail(book_id) else {
            return;
        };
        let mut updated_ids = detail.collection_ids;
        let result = if updated_ids.contains(&col_id) {
            updated_ids.retain(|&id| id != col_id);
            self.db.remove_book_from_collection(col_id, book_id)
        } else {
            updated_ids.push(col_id);
            self.db.add_book_to_collection(col_id, book_id)
        };
        if let Err(err) = result {
            self.show_toast(&format!("更新收藏夾失敗：{err}"));
            return;
        }
        // Update collection pills in place without reopening the book archive.
        if let Some(win) = self.win.upgrade() {
            let rows = self.build_detail_collection_rows(&updated_ids);
            win.set_detail_collection_rows(ModelRc::new(VecModel::from(rows)));
        }
        self.refresh_sidebar();
    }

    /// Load View B large cover from bounded disk WebP immediately; returns `(image, needs_hidpi_upgrade)`.
    fn load_cover_image(&self, book_id: i64, rel_path: &str, target_width: u32) -> (Image, bool) {
        if let Some(bytes) = read_bounded_thumb_bytes(&self.thumbs_dir, rel_path)
            && let Ok(decoded) = decode_and_prescale(PagePayload::Encoded(bytes), target_width)
        {
            let needs_upgrade = decoded.width < target_width;
            return (decoded_to_slint_image(&decoded), needs_upgrade);
        }
        let cached = self
            .thumb_cache
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .get(book_id);
        if let Some(img) = cached {
            let needs_upgrade = img.width < target_width;
            return (decoded_to_slint_image(&img), needs_upgrade);
        }
        (Image::default(), true)
    }

    pub(super) fn copy_text_with_toast(&self, text: &str, label: &str) {
        let trimmed = text.trim();
        if trimmed.is_empty() {
            return;
        }
        if win_platform::copy_text_to_clipboard(trimmed) {
            self.show_toast(&format!("已複製{label}：{trimmed}"));
        } else {
            self.show_toast("寫入系統剪貼簿失敗");
        }
    }

    pub(super) fn copy_detail_tag_group(&self, group_label: &str) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        let Ok(detail) = self.db.get_book_detail(book_id) else {
            return;
        };
        let namespaces: &[TagNamespace] = if group_label.contains("原作") {
            &[TagNamespace::Parody]
        } else if group_label.contains("角色") {
            &[TagNamespace::Character]
        } else if group_label.contains("標籤") {
            &[
                TagNamespace::Female,
                TagNamespace::Male,
                TagNamespace::Mixed,
            ]
        } else if group_label.contains("作者") {
            &[TagNamespace::Artist]
        } else if group_label.contains("社團") {
            &[TagNamespace::Group]
        } else if group_label.contains("語言") {
            &[TagNamespace::Language]
        } else if group_label.contains("分類") {
            &[TagNamespace::Category]
        } else {
            &[TagNamespace::Other]
        };
        let names: Vec<&str> = detail
            .tags
            .iter()
            .filter(|t| namespaces.contains(&t.namespace))
            .map(|t| t.name.as_str())
            .collect();
        if names.is_empty() {
            return;
        }
        let joined = names.join(", ");
        if win_platform::copy_text_to_clipboard(&joined) {
            self.show_toast(&format!(
                "已複製 {group_label}（{} 項）：{joined}",
                names.len()
            ));
        }
    }

    pub(super) fn copy_detail_all_info(&self) {
        let Some(book_id) = self.detail_book_id else {
            return;
        };
        let Ok(detail) = self.db.get_book_detail(book_id) else {
            return;
        };
        let mut lines = vec![format!("標題: {}", detail.title)];
        if !detail.title_jp.is_empty() {
            lines.push(format!("原標題: {}", detail.title_jp));
        }
        for (label, ns) in [
            ("作者", TagNamespace::Artist),
            ("社團", TagNamespace::Group),
            ("原作", TagNamespace::Parody),
        ] {
            let names: Vec<&str> = detail
                .tags
                .iter()
                .filter(|t| t.namespace == ns)
                .map(|t| t.name.as_str())
                .collect();
            if !names.is_empty() {
                lines.push(format!("{label}: {}", names.join(", ")));
            }
        }
        let all_tags: Vec<String> = detail
            .tags
            .iter()
            .map(|t| format!("{}:{}", t.namespace, t.name))
            .collect();
        if !all_tags.is_empty() {
            lines.push(format!("標籤: {}", all_tags.join(", ")));
        }
        lines.push(format!("頁數: {}", detail.page_count));
        for (label, value) in [
            ("原始檔名", detail.raw_filename.as_str()),
            ("檔案路徑", detail.file_path.as_str()),
            ("封面 SHA-1", detail.cover_sha1.as_str()),
            ("來源網址", detail.source_url.as_str()),
        ] {
            if !value.is_empty() {
                lines.push(format!("{label}: {value}"));
            }
        }
        if win_platform::copy_text_to_clipboard(&lines.join("\r\n")) {
            self.show_toast("已複製同人本完整資訊至剪貼簿");
        }
    }
}
