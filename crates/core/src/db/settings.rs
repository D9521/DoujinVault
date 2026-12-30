//! Dirty-checked `AppSettings`, KV settings, and custom third-party metadata source persistence.

use super::{Database, unix_now_secs};
use crate::error::DbError;
use crate::model::{
    AppSettings, BatchIntervalPreset, CardDensity, CoverFit, CustomMetadataSource, EdgeSensitivity,
    ProxyMode, ReaderResizeFilter, ReaderSharpenLevel, ReadingDirection, RendererBackend,
    SortOrder, ThumbQualityPreset, TitleDisplayMode, UiFontScale, ViewMode, WindowGeometry,
};
use rusqlite::{OptionalExtension, params};
use std::collections::HashMap;

impl Database {
    // ── Custom Third-Party Metadata Sources ──────────────────────────────────

    pub fn list_custom_meta_sources(&self) -> Result<Vec<CustomMetadataSource>, DbError> {
        let mut stmt = self.conn.prepare(
            "SELECT id, name, search_url_template, api_key, enabled
             FROM custom_meta_sources
             ORDER BY id ASC",
        )?;
        let rows = stmt
            .query_map([], |r| {
                Ok(CustomMetadataSource {
                    id: r.get(0)?,
                    name: r.get(1)?,
                    search_url_template: r.get(2)?,
                    api_key: r.get(3)?,
                    enabled: r.get::<_, i64>(4)? != 0,
                })
            })?
            .collect::<Result<Vec<_>, _>>()?;
        Ok(rows)
    }

    pub fn add_custom_meta_source(
        &self,
        name: &str,
        search_url_template: &str,
        api_key: &str,
    ) -> Result<i64, DbError> {
        let clean_name = name.trim();
        let clean_url = search_url_template.trim();
        if clean_name.is_empty() || clean_url.is_empty() {
            return Err(DbError::InvalidQuery(
                "來源名稱與 API 搜尋模板網址不可為空".to_string(),
            ));
        }
        if !clean_url.starts_with("http://") && !clean_url.starts_with("https://") {
            return Err(DbError::InvalidQuery(
                "API 網址必須以 http:// 或 https:// 開頭".to_string(),
            ));
        }
        self.conn.execute(
            "INSERT INTO custom_meta_sources (name, search_url_template, api_key, enabled, created_at)
             VALUES (?1, ?2, ?3, 1, ?4)
             ON CONFLICT(name) DO UPDATE SET
                search_url_template = excluded.search_url_template,
                api_key = excluded.api_key,
                enabled = 1",
            params![clean_name, clean_url, api_key.trim(), unix_now_secs()],
        )?;
        let id: i64 = self.conn.query_row(
            "SELECT id FROM custom_meta_sources WHERE name = ?1",
            params![clean_name],
            |r| r.get(0),
        )?;
        Ok(id)
    }

    pub fn delete_custom_meta_source(&self, id: i64) -> Result<(), DbError> {
        self.conn
            .execute("DELETE FROM custom_meta_sources WHERE id = ?1", params![id])?;
        Ok(())
    }

    // ── Key-Value & AppSettings Persistence (Dirty-Checked for SSD Longevity) ──

    pub fn load_kv_setting(&self, key: &str) -> Result<Option<String>, DbError> {
        self.conn
            .query_row(
                "SELECT value FROM app_settings WHERE key = ?1",
                params![key],
                |r| r.get(0),
            )
            .optional()
            .map_err(DbError::from)
    }

    pub fn save_kv_setting(&self, key: &str, value: &str) -> Result<(), DbError> {
        if self.load_kv_setting(key)?.as_deref() == Some(value) {
            return Ok(());
        }
        self.conn.execute(
            "INSERT INTO app_settings (key, value) VALUES (?1, ?2)
             ON CONFLICT(key) DO UPDATE SET value = excluded.value
             WHERE app_settings.value != excluded.value",
            params![key, value],
        )?;
        Ok(())
    }

    pub fn load_settings(&self) -> Result<AppSettings, DbError> {
        let mut settings = AppSettings::default();
        let mut has_explicit_proxy_mode = false;
        let mut stmt = self.conn.prepare("SELECT key, value FROM app_settings")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        for row in rows {
            let (k, v) = row?;
            apply_setting_kv(&mut settings, &k, v, &mut has_explicit_proxy_mode);
        }
        // Forward-compatible migration for legacy DBs with custom `proxy_url` but no `proxy_mode`.
        if !has_explicit_proxy_mode && !settings.proxy_url.trim().is_empty() {
            settings.proxy_mode = ProxyMode::Custom;
        }
        Ok(settings)
    }

    /// Dirty-checked settings persistence: compares against stored rows and only writes changed keys.
    pub fn save_settings(&mut self, settings: &AppSettings) -> Result<(), DbError> {
        let desired = serialize_settings_pairs(settings);
        let existing = self.load_all_raw_settings()?;

        let changed: Vec<(&'static str, String)> = desired
            .into_iter()
            .filter(|(k, v)| existing.get(*k).map(String::as_str) != Some(v.as_str()))
            .collect();
        if changed.is_empty() {
            return Ok(());
        }

        let tx = self.conn.transaction()?;
        {
            let mut stmt = tx.prepare(
                "INSERT INTO app_settings (key, value) VALUES (?1, ?2)
                 ON CONFLICT(key) DO UPDATE SET value = excluded.value
                 WHERE app_settings.value != excluded.value",
            )?;
            for (k, v) in changed {
                stmt.execute(params![k, v])?;
            }
        }
        tx.commit()?;
        Ok(())
    }

    fn load_all_raw_settings(&self) -> Result<HashMap<String, String>, DbError> {
        let mut stmt = self.conn.prepare("SELECT key, value FROM app_settings")?;
        let rows = stmt.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?)))?;
        let mut map = HashMap::new();
        for row in rows {
            let (k, v) = row?;
            map.insert(k, v);
        }
        Ok(map)
    }

    pub fn load_window_geometry(&self) -> Result<Option<WindowGeometry>, DbError> {
        let Some(raw) = self.load_kv_setting("window_geometry")? else {
            return Ok(None);
        };
        let parts: Vec<&str> = raw.split(',').collect();
        if parts.len() != 5 {
            return Ok(None);
        }
        let (Ok(x), Ok(y), Ok(w), Ok(h)) = (
            parts[0].parse::<i32>(),
            parts[1].parse::<i32>(),
            parts[2].parse::<u32>(),
            parts[3].parse::<u32>(),
        ) else {
            return Ok(None);
        };
        if w < 640 || h < 480 {
            return Ok(None);
        }
        Ok(Some(WindowGeometry {
            x,
            y,
            width: w,
            height: h,
            maximized: parts[4] == "1",
        }))
    }

    pub fn save_window_geometry(&self, geom: &WindowGeometry) -> Result<(), DbError> {
        let encoded = format!(
            "{},{},{},{},{}",
            geom.x,
            geom.y,
            geom.width.max(960),
            geom.height.max(620),
            i32::from(geom.maximized)
        );
        self.save_kv_setting("window_geometry", &encoded)
    }
}

fn serialize_settings_pairs(settings: &AppSettings) -> Vec<(&'static str, String)> {
    let bool_str = |b: bool| if b { "1" } else { "0" }.to_string();
    vec![
        (
            "auto_scan_on_startup",
            bool_str(settings.auto_scan_on_startup),
        ),
        (
            "watch_library_folders",
            bool_str(settings.watch_library_folders),
        ),
        ("card_density", settings.card_density.as_str().to_string()),
        ("cover_fit", settings.cover_fit.as_str().to_string()),
        (
            "default_sort_order",
            settings.default_sort_order.as_str().to_string(),
        ),
        ("default_sort_asc", bool_str(settings.default_sort_asc)),
        (
            "title_display_mode",
            settings.title_display_mode.as_str().to_string(),
        ),
        ("thumb_quality", settings.thumb_quality.as_str().to_string()),
        ("ui_font_family", settings.ui_font_family.clone()),
        ("ui_font_scale", settings.ui_font_scale.as_str().to_string()),
        ("offline_db_path", settings.offline_db_path.clone()),
        ("eh_translation_path", settings.eh_translation_path.clone()),
        ("nhentai_api_key", settings.nhentai_api_key.clone()),
        ("saucenao_api_key", settings.saucenao_api_key.clone()),
        ("proxy_mode", settings.proxy_mode.as_str().to_string()),
        ("proxy_url", settings.proxy_url.clone()),
        (
            "batch_interval_preset",
            settings.batch_interval_preset.as_str().to_string(),
        ),
        (
            "auto_fallback_ehentai",
            bool_str(settings.auto_fallback_ehentai),
        ),
        (
            "default_view_mode",
            settings.default_view_mode.as_str().to_string(),
        ),
        (
            "reading_direction",
            settings.reading_direction.as_str().to_string(),
        ),
        (
            "edge_sensitivity",
            settings.edge_sensitivity.as_str().to_string(),
        ),
        (
            "double_page_single_cover",
            bool_str(settings.double_page_single_cover),
        ),
        (
            "reader_resize_filter",
            settings.reader_resize_filter.as_str().to_string(),
        ),
        (
            "reader_upscale_small_pages",
            bool_str(settings.reader_upscale_small_pages),
        ),
        (
            "reader_sharpen",
            settings.reader_sharpen.as_str().to_string(),
        ),
        (
            "renderer_backend",
            settings.renderer_backend.as_str().to_string(),
        ),
        ("page_cache_mb", settings.page_cache_mb.to_string()),
        (
            "preload_pages",
            settings.preload_pages.clamp(1, 4).to_string(),
        ),
        (
            "reader_show_corner_page",
            bool_str(settings.reader_show_corner_page),
        ),
        (
            "reader_strip_width_px",
            settings.clamped_strip_width_px().to_string(),
        ),
        (
            "reader_slideshow_secs",
            settings.clamped_slideshow_secs().to_string(),
        ),
        ("lan_server_enabled", bool_str(settings.lan_server_enabled)),
        ("lan_server_port", settings.clamped_lan_port().to_string()),
        (
            "lan_server_bind_lan",
            bool_str(settings.lan_server_bind_lan),
        ),
        ("lan_server_token", settings.lan_server_token.clone()),
    ]
}

fn apply_setting_kv(
    settings: &mut AppSettings,
    k: &str,
    v: String,
    has_explicit_proxy_mode: &mut bool,
) {
    match k {
        "auto_scan_on_startup" => settings.auto_scan_on_startup = parse_bool_setting(&v, false),
        "watch_library_folders" => settings.watch_library_folders = parse_bool_setting(&v, false),
        "card_density" => settings.card_density = CardDensity::from_str_db(&v),
        "cover_fit" => settings.cover_fit = CoverFit::from_str_db(&v),
        "default_sort_order" => settings.default_sort_order = SortOrder::from_str_db(&v),
        "default_sort_asc" => settings.default_sort_asc = parse_bool_setting(&v, false),
        "title_display_mode" => settings.title_display_mode = TitleDisplayMode::from_str_db(&v),
        "thumb_quality" => settings.thumb_quality = ThumbQualityPreset::from_str_db(&v),
        "ui_font_family" => settings.ui_font_family = v,
        "ui_font_scale" => settings.ui_font_scale = UiFontScale::from_str_db(&v),
        "offline_db_path" => settings.offline_db_path = v,
        "eh_translation_path" => settings.eh_translation_path = v,
        "nhentai_api_key" => settings.nhentai_api_key = v,
        "saucenao_api_key" => settings.saucenao_api_key = v,
        "proxy_mode" => {
            settings.proxy_mode = ProxyMode::from_str_db(&v);
            *has_explicit_proxy_mode = true;
        }
        "proxy_url" => settings.proxy_url = v,
        "batch_interval_preset" => {
            settings.batch_interval_preset = BatchIntervalPreset::from_str_db(&v);
        }
        "auto_fallback_ehentai" => settings.auto_fallback_ehentai = parse_bool_setting(&v, true),
        "default_view_mode" => settings.default_view_mode = ViewMode::from_str_db(&v),
        "reading_direction" => settings.reading_direction = ReadingDirection::from_str_db(&v),
        "edge_sensitivity" => settings.edge_sensitivity = EdgeSensitivity::from_str_db(&v),
        "double_page_single_cover" => {
            settings.double_page_single_cover = parse_bool_setting(&v, true);
        }
        "page_cache_mb" => {
            if let Ok(mb) = v.parse::<u32>() {
                settings.page_cache_mb = mb;
            }
        }
        "preload_pages" => {
            if let Ok(p) = v.parse::<u8>() {
                settings.preload_pages = p.clamp(1, 4);
            }
        }
        "reader_resize_filter" => {
            settings.reader_resize_filter = ReaderResizeFilter::from_str_db(&v);
        }
        "reader_upscale_small_pages" => {
            settings.reader_upscale_small_pages = parse_bool_setting(&v, true);
        }
        "reader_sharpen" => settings.reader_sharpen = ReaderSharpenLevel::from_str_db(&v),
        "renderer_backend" => settings.renderer_backend = RendererBackend::from_str_db(&v),
        "reader_show_corner_page" => {
            settings.reader_show_corner_page = parse_bool_setting(&v, true);
        }
        "reader_strip_width_px" => {
            if let Ok(px) = v.parse::<u32>() {
                settings.reader_strip_width_px = px.clamp(600, 2400);
            }
        }
        "reader_slideshow_secs" => {
            if let Ok(secs) = v.parse::<u32>() {
                settings.reader_slideshow_secs = secs.clamp(2, 60);
            }
        }
        "lan_server_enabled" => settings.lan_server_enabled = parse_bool_setting(&v, false),
        "lan_server_port" => {
            if let Ok(p) = v.parse::<u16>() {
                settings.lan_server_port = if p < 1024 { 8787 } else { p };
            }
        }
        "lan_server_bind_lan" => settings.lan_server_bind_lan = parse_bool_setting(&v, false),
        "lan_server_token" => settings.lan_server_token = v,
        _ => {}
    }
}

fn parse_bool_setting(raw: &str, default: bool) -> bool {
    match raw.trim().to_ascii_lowercase().as_str() {
        "1" | "true" | "yes" | "on" => true,
        "0" | "false" | "no" | "off" => false,
        _ => default,
    }
}
