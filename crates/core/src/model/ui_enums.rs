//! UI appearance, thumbnail quality, sorting, batch rate, and proxy mode enums.

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ThumbQualityPreset {
    /// Compact: 360px / WebP Q80
    Compact,
    /// Standard HD (default): 520px / WebP Q88
    #[default]
    StandardHd,
    /// Ultra HD: 720px / WebP Q92
    UltraHd,
}

impl ThumbQualityPreset {
    pub fn width(self) -> u32 {
        match self {
            Self::Compact => 360,
            Self::StandardHd => 520,
            Self::UltraHd => 720,
        }
    }

    pub fn webp_quality(self) -> f32 {
        match self {
            Self::Compact => 80.0,
            Self::StandardHd => 88.0,
            Self::UltraHd => 92.0,
        }
    }

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::StandardHd => "standard_hd",
            Self::UltraHd => "ultra_hd",
        }
    }

    pub fn from_str_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "compact" | "360" => Self::Compact,
            "ultra_hd" | "ultra" | "720" => Self::UltraHd,
            _ => Self::StandardHd,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            Self::Compact => 0,
            Self::StandardHd => 1,
            Self::UltraHd => 2,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            0 => Self::Compact,
            2 => Self::UltraHd,
            _ => Self::StandardHd,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CardDensity {
    Compact,
    #[default]
    Standard,
    Spacious,
}

impl CardDensity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Standard => "standard",
            Self::Spacious => "spacious",
        }
    }

    pub fn from_str_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "compact" => Self::Compact,
            "spacious" => Self::Spacious,
            _ => Self::Standard,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            Self::Compact => 0,
            Self::Standard => 1,
            Self::Spacious => 2,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            0 => Self::Compact,
            2 => Self::Spacious,
            _ => Self::Standard,
        }
    }

    /// Target logical column divisor width for responsive grid calculation.
    pub fn target_card_width(self) -> i32 {
        match self {
            Self::Compact => 182,
            Self::Standard => 220,
            Self::Spacious => 274,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum CoverFit {
    #[default]
    Cover,
    Contain,
}

impl CoverFit {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cover => "cover",
            Self::Contain => "contain",
        }
    }

    pub fn from_str_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "contain" => Self::Contain,
            _ => Self::Cover,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            Self::Cover => 0,
            Self::Contain => 1,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::Contain,
            _ => Self::Cover,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum TitleDisplayMode {
    /// Display the original archive/folder filename stem directly without renaming.
    #[default]
    OriginalFilename,
    /// Display parsed or online-fetched English/standard metadata title.
    Standard,
    /// Prefer online-fetched Japanese metadata title when available.
    PreferJapanese,
}

impl TitleDisplayMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::OriginalFilename => "original_filename",
            Self::Standard => "standard",
            Self::PreferJapanese => "prefer_japanese",
        }
    }

    pub fn from_str_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "standard" | "metadata_title" | "parsed" => Self::Standard,
            "prefer_japanese" | "jp" | "japanese" => Self::PreferJapanese,
            _ => Self::OriginalFilename,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            Self::OriginalFilename => 0,
            Self::Standard => 1,
            Self::PreferJapanese => 2,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::Standard,
            2 => Self::PreferJapanese,
            _ => Self::OriginalFilename,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum BatchIntervalPreset {
    /// Conservative (1.5x slower interval to minimize 429 risk)
    Conservative,
    /// Standard (1.0x default rate limits)
    #[default]
    Standard,
    /// Faster (0.65x interval for quicker batch completion)
    Fast,
}

impl BatchIntervalPreset {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Conservative => "conservative",
            Self::Standard => "standard",
            Self::Fast => "fast",
        }
    }

    pub fn from_str_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "conservative" => Self::Conservative,
            "fast" => Self::Fast,
            _ => Self::Standard,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            Self::Conservative => 0,
            Self::Standard => 1,
            Self::Fast => 2,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            0 => Self::Conservative,
            2 => Self::Fast,
            _ => Self::Standard,
        }
    }

    /// Scale a base host interval in milliseconds according to the preset.
    pub fn scale_millis(self, base_ms: u64) -> u64 {
        match self {
            Self::Conservative => (base_ms * 3) / 2,
            Self::Standard => base_ms,
            Self::Fast => ((base_ms * 65) / 100).max(300),
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ProxyMode {
    /// Follow OS system proxy (Windows Internet Settings) and environment proxy variables.
    #[default]
    System,
    /// Connect directly without any system or environment proxy.
    Direct,
    /// Connect through a user-configured proxy URL.
    Custom,
}

impl ProxyMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::System => "system",
            Self::Direct => "direct",
            Self::Custom => "custom",
        }
    }

    pub fn from_str_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "direct" => Self::Direct,
            "custom" => Self::Custom,
            _ => Self::System,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            Self::System => 0,
            Self::Direct => 1,
            Self::Custom => 2,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::Direct,
            2 => Self::Custom,
            _ => Self::System,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum SortOrder {
    #[default]
    ImportedDesc,
    TitleAsc,
    PageCountDesc,
    RatingDesc,
    LastReadDesc,
}

impl SortOrder {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::ImportedDesc => "imported_desc",
            Self::TitleAsc => "title_asc",
            Self::PageCountDesc => "page_count_desc",
            Self::RatingDesc => "rating_desc",
            Self::LastReadDesc => "last_read_desc",
        }
    }

    pub fn from_str_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "title_asc" => Self::TitleAsc,
            "page_count_desc" => Self::PageCountDesc,
            "rating_desc" => Self::RatingDesc,
            "last_read_desc" => Self::LastReadDesc,
            _ => Self::ImportedDesc,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            Self::ImportedDesc => 0,
            Self::TitleAsc => 1,
            Self::PageCountDesc => 2,
            Self::RatingDesc => 3,
            Self::LastReadDesc => 4,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::TitleAsc,
            2 => Self::PageCountDesc,
            3 => Self::RatingDesc,
            4 => Self::LastReadDesc,
            _ => Self::ImportedDesc,
        }
    }

    pub fn default_direction(self) -> SortDirection {
        match self {
            Self::TitleAsc => SortDirection::Asc,
            Self::ImportedDesc | Self::PageCountDesc | Self::RatingDesc | Self::LastReadDesc => {
                SortDirection::Desc
            }
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum SortDirection {
    #[default]
    Desc,
    Asc,
}

impl SortDirection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Desc => "desc",
            Self::Asc => "asc",
        }
    }

    pub fn from_str_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "asc" => Self::Asc,
            _ => Self::Desc,
        }
    }

    pub fn toggled(self) -> Self {
        match self {
            Self::Desc => Self::Asc,
            Self::Asc => Self::Desc,
        }
    }

    pub fn is_asc(self) -> bool {
        matches!(self, Self::Asc)
    }
}

pub const DEFAULT_UI_FONT_FAMILY: &str = "Microsoft JhengHei";

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum UiFontScale {
    /// 92% compact UI text scale
    Compact,
    /// 100% standard UI text scale (default)
    #[default]
    Standard,
    /// 110% comfortable UI text scale
    Comfortable,
    /// 120% large UI text scale
    Large,
}

impl UiFontScale {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Compact => "compact",
            Self::Standard => "standard",
            Self::Comfortable => "comfortable",
            Self::Large => "large",
        }
    }

    pub fn from_str_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "compact" | "92" => Self::Compact,
            "comfortable" | "110" => Self::Comfortable,
            "large" | "120" => Self::Large,
            _ => Self::Standard,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            Self::Compact => 0,
            Self::Standard => 1,
            Self::Comfortable => 2,
            Self::Large => 3,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            0 => Self::Compact,
            2 => Self::Comfortable,
            3 => Self::Large,
            _ => Self::Standard,
        }
    }

    pub fn factor(self) -> f32 {
        match self {
            Self::Compact => 0.92,
            Self::Standard => 1.0,
            Self::Comfortable => 1.10,
            Self::Large => 1.20,
        }
    }
}
