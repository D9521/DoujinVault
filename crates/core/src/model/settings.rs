//! Application settings model with credential-redacted `Debug` formatting.

use super::{
    BatchIntervalPreset, CardDensity, CoverFit, DEFAULT_UI_FONT_FAMILY, EdgeSensitivity, ProxyMode,
    ReaderResizeFilter, ReaderSharpenLevel, ReadingDirection, RendererBackend, SortOrder,
    ThumbQualityPreset, TitleDisplayMode, UiFontScale, ViewMode,
};
use crate::metadata::proxy::redact_proxy_url;
use serde::{Deserialize, Serialize};
use std::fmt;

#[derive(Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSettings {
    // Tab 1: Library & Scan
    pub auto_scan_on_startup: bool,
    pub watch_library_folders: bool,

    // Tab 2: Appearance & Thumbnail Quality
    pub card_density: CardDensity,
    pub cover_fit: CoverFit,
    pub default_sort_order: SortOrder,
    pub default_sort_asc: bool,
    pub title_display_mode: TitleDisplayMode,
    pub thumb_quality: ThumbQualityPreset,
    pub ui_font_family: String,
    pub ui_font_scale: UiFontScale,

    // Tab 3: Reader Experience
    pub default_view_mode: ViewMode,
    pub reading_direction: ReadingDirection,
    pub edge_sensitivity: EdgeSensitivity,
    pub double_page_single_cover: bool,
    pub page_cache_mb: u32,
    pub preload_pages: u8,
    pub reader_resize_filter: ReaderResizeFilter,
    pub reader_upscale_small_pages: bool,
    pub reader_sharpen: ReaderSharpenLevel,
    pub renderer_backend: RendererBackend,
    pub reader_show_corner_page: bool,
    pub reader_strip_width_px: u32,
    pub reader_slideshow_secs: u32,

    // Tab 4: Metadata & Network
    pub offline_db_path: String,
    pub eh_translation_path: String,
    pub nhentai_api_key: String,
    pub saucenao_api_key: String,
    pub proxy_mode: ProxyMode,
    pub proxy_url: String,
    pub batch_interval_preset: BatchIntervalPreset,
    pub auto_fallback_ehentai: bool,

    // Optional LAN Web / OPDS Streaming (#18, disabled by default)
    pub lan_server_enabled: bool,
    pub lan_server_port: u16,
    pub lan_server_bind_lan: bool,
    pub lan_server_token: String,
}

impl fmt::Debug for AppSettings {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.debug_struct("AppSettings")
            .field("auto_scan_on_startup", &self.auto_scan_on_startup)
            .field("watch_library_folders", &self.watch_library_folders)
            .field("card_density", &self.card_density)
            .field("cover_fit", &self.cover_fit)
            .field("default_sort_order", &self.default_sort_order)
            .field("default_sort_asc", &self.default_sort_asc)
            .field("title_display_mode", &self.title_display_mode)
            .field("thumb_quality", &self.thumb_quality)
            .field("ui_font_family", &self.ui_font_family)
            .field("ui_font_scale", &self.ui_font_scale)
            .field("default_view_mode", &self.default_view_mode)
            .field("reading_direction", &self.reading_direction)
            .field("edge_sensitivity", &self.edge_sensitivity)
            .field("double_page_single_cover", &self.double_page_single_cover)
            .field("page_cache_mb", &self.page_cache_mb)
            .field("preload_pages", &self.preload_pages)
            .field("reader_resize_filter", &self.reader_resize_filter)
            .field(
                "reader_upscale_small_pages",
                &self.reader_upscale_small_pages,
            )
            .field("reader_sharpen", &self.reader_sharpen)
            .field("renderer_backend", &self.renderer_backend)
            .field("reader_show_corner_page", &self.reader_show_corner_page)
            .field("reader_strip_width_px", &self.reader_strip_width_px)
            .field("reader_slideshow_secs", &self.reader_slideshow_secs)
            .field("offline_db_path", &self.offline_db_path)
            .field("eh_translation_path", &self.eh_translation_path)
            .field(
                "nhentai_api_key",
                &if self.nhentai_api_key.is_empty() {
                    ""
                } else {
                    "[REDACTED]"
                },
            )
            .field(
                "saucenao_api_key",
                &if self.saucenao_api_key.is_empty() {
                    ""
                } else {
                    "[REDACTED]"
                },
            )
            .field("proxy_mode", &self.proxy_mode)
            .field("proxy_url", &redact_proxy_url(&self.proxy_url))
            .field("batch_interval_preset", &self.batch_interval_preset)
            .field("auto_fallback_ehentai", &self.auto_fallback_ehentai)
            .field("lan_server_enabled", &self.lan_server_enabled)
            .field("lan_server_port", &self.lan_server_port)
            .field("lan_server_bind_lan", &self.lan_server_bind_lan)
            .field(
                "lan_server_token",
                &if self.lan_server_token.is_empty() {
                    ""
                } else {
                    "[REDACTED]"
                },
            )
            .finish()
    }
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            auto_scan_on_startup: false,
            watch_library_folders: false,
            card_density: CardDensity::Standard,
            cover_fit: CoverFit::Cover,
            default_sort_order: SortOrder::ImportedDesc,
            default_sort_asc: false,
            title_display_mode: TitleDisplayMode::OriginalFilename,
            thumb_quality: ThumbQualityPreset::StandardHd,
            ui_font_family: DEFAULT_UI_FONT_FAMILY.to_string(),
            ui_font_scale: UiFontScale::Standard,
            default_view_mode: ViewMode::FitWidth,
            reading_direction: ReadingDirection::Rtl,
            edge_sensitivity: EdgeSensitivity::Standard,
            double_page_single_cover: true,
            page_cache_mb: 256,
            preload_pages: 2,
            reader_resize_filter: ReaderResizeFilter::Lanczos3,
            reader_upscale_small_pages: true,
            reader_sharpen: ReaderSharpenLevel::Off,
            renderer_backend: RendererBackend::Software,
            reader_show_corner_page: true,
            reader_strip_width_px: 1100,
            reader_slideshow_secs: 5,
            offline_db_path: String::new(),
            eh_translation_path: String::new(),
            nhentai_api_key: String::new(),
            saucenao_api_key: String::new(),
            proxy_mode: ProxyMode::System,
            proxy_url: String::new(),
            batch_interval_preset: BatchIntervalPreset::Standard,
            auto_fallback_ehentai: true,
            lan_server_enabled: false,
            lan_server_port: 8787,
            lan_server_bind_lan: false,
            lan_server_token: String::new(),
        }
    }
}

impl AppSettings {
    pub fn clamped_cache_bytes(&self) -> usize {
        let mb = match self.page_cache_mb {
            0..=191 => 128,
            192..=383 => 256,
            384..=767 => 512,
            _ => 1024,
        };
        (mb as usize) * 1024 * 1024
    }

    pub fn clamped_preload_pages(&self) -> usize {
        usize::from(self.preload_pages.clamp(1, 4))
    }

    pub fn clamped_strip_width_px(&self) -> u32 {
        self.reader_strip_width_px.clamp(600, 2400)
    }

    pub fn clamped_slideshow_secs(&self) -> u32 {
        self.reader_slideshow_secs.clamp(2, 60)
    }

    pub fn clamped_lan_port(&self) -> u16 {
        if self.lan_server_port < 1024 {
            8787
        } else {
            self.lan_server_port
        }
    }
}
