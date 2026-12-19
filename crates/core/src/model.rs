use serde::{Deserialize, Serialize};
use std::fmt;
use std::path::Path;

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum BookFormat {
    Cbz,
    Zip,
    Cbr,
    Rar,
    Epub,
    Pdf,
}

impl BookFormat {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Cbz => "cbz",
            Self::Zip => "zip",
            Self::Cbr => "cbr",
            Self::Rar => "rar",
            Self::Epub => "epub",
            Self::Pdf => "pdf",
        }
    }

    pub fn display_badge(self) -> &'static str {
        match self {
            Self::Cbz => "CBZ",
            Self::Zip => "ZIP",
            Self::Cbr => "CBR",
            Self::Rar => "RAR",
            Self::Epub => "EPUB",
            Self::Pdf => "PDF",
        }
    }

    pub fn from_extension(ext: &str) -> Option<Self> {
        match ext.to_ascii_lowercase().as_str() {
            "cbz" => Some(Self::Cbz),
            "zip" => Some(Self::Zip),
            "cbr" => Some(Self::Cbr),
            "rar" => Some(Self::Rar),
            "epub" => Some(Self::Epub),
            "pdf" => Some(Self::Pdf),
            _ => None,
        }
    }

    pub fn from_path(path: &Path) -> Option<Self> {
        path.extension()
            .and_then(|e| e.to_str())
            .and_then(Self::from_extension)
    }
}

impl fmt::Display for BookFormat {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum TagNamespace {
    Parody,
    Character,
    Female,
    Male,
    Mixed,
    Artist,
    Group,
    Language,
    Category,
    Other,
}

impl TagNamespace {
    pub const ALL: [Self; 10] = [
        Self::Parody,
        Self::Character,
        Self::Female,
        Self::Male,
        Self::Mixed,
        Self::Artist,
        Self::Group,
        Self::Language,
        Self::Category,
        Self::Other,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Parody => "parody",
            Self::Character => "character",
            Self::Female => "female",
            Self::Male => "male",
            Self::Mixed => "mixed",
            Self::Artist => "artist",
            Self::Group => "group",
            Self::Language => "language",
            Self::Category => "category",
            Self::Other => "other",
        }
    }

    pub fn display_zh(self) -> &'static str {
        match self {
            Self::Parody => "原作",
            Self::Character => "角色",
            Self::Female => "女性",
            Self::Male => "男性",
            Self::Mixed => "混合",
            Self::Artist => "作者",
            Self::Group => "社團",
            Self::Language => "語言",
            Self::Category => "分類",
            Self::Other => "其他",
        }
    }

    pub fn from_str_loose(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "parody" | "parodies" | "原作" => Some(Self::Parody),
            "character" | "characters" | "角色" => Some(Self::Character),
            "female" | "f" | "女性" => Some(Self::Female),
            "male" | "m" | "男性" => Some(Self::Male),
            "mixed" | "tag" | "tags" | "混合" => Some(Self::Mixed),
            "artist" | "artists" | "作者" => Some(Self::Artist),
            "group" | "groups" | "circle" | "社團" => Some(Self::Group),
            "language" | "languages" | "lang" | "語言" => Some(Self::Language),
            "category" | "categories" | "分類" => Some(Self::Category),
            "other" | "misc" | "cosplayer" | "reclass" | "其他" => Some(Self::Other),
            _ => None,
        }
    }

    /// UI index order for the visual metadata tag editor pill bar.
    pub fn to_editor_index(self) -> i32 {
        match self {
            Self::Artist => 0,
            Self::Group => 1,
            Self::Parody => 2,
            Self::Character => 3,
            Self::Female => 4,
            Self::Male => 5,
            Self::Mixed => 6,
            Self::Language => 7,
            Self::Category => 8,
            Self::Other => 9,
        }
    }

    pub fn from_editor_index(idx: i32) -> Self {
        match idx {
            0 => Self::Artist,
            1 => Self::Group,
            2 => Self::Parody,
            3 => Self::Character,
            4 => Self::Female,
            5 => Self::Male,
            6 => Self::Mixed,
            7 => Self::Language,
            8 => Self::Category,
            _ => Self::Other,
        }
    }
}

impl fmt::Display for TagNamespace {
    fn fmt(&self, f: &mut fmt::Formatter<'_>) -> fmt::Result {
        f.write_str(self.as_str())
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum MetadataStatus {
    Unmatched,
    Tier0,
    Tier1,
    Tier2,
    Manual,
}

impl MetadataStatus {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Unmatched => "unmatched",
            Self::Tier0 => "tier0",
            Self::Tier1 => "tier1",
            Self::Tier2 => "tier2",
            Self::Manual => "manual",
        }
    }

    pub fn from_str_db(s: &str) -> Self {
        match s {
            "unmatched" => Self::Unmatched,
            "tier0" => Self::Tier0,
            "tier1" => Self::Tier1,
            "tier2" => Self::Tier2,
            "manual" => Self::Manual,
            _ => Self::Unmatched,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ViewMode {
    #[default]
    FitWidth,
    FitHeight,
    DoublePageRtl,
    VerticalStrip,
}

impl ViewMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::FitWidth => "fit_width",
            Self::FitHeight => "fit_height",
            Self::DoublePageRtl => "double_page_rtl",
            Self::VerticalStrip => "vertical_strip",
        }
    }

    pub fn from_str_db(s: &str) -> Self {
        match s {
            "fit_height" => Self::FitHeight,
            "double_page_rtl" => Self::DoublePageRtl,
            "vertical_strip" => Self::VerticalStrip,
            _ => Self::FitWidth,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ReadingDirection {
    #[default]
    Rtl,
    Ltr,
}

impl ReadingDirection {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Rtl => "rtl",
            Self::Ltr => "ltr",
        }
    }

    pub fn from_str_db(s: &str) -> Self {
        match s {
            "ltr" => Self::Ltr,
            _ => Self::Rtl,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum EdgeSensitivity {
    #[default]
    Standard,
    Sensitive,
    Disabled,
}

impl EdgeSensitivity {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::Sensitive => "sensitive",
            Self::Disabled => "disabled",
        }
    }

    pub fn from_str_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "sensitive" => Self::Sensitive,
            "disabled" | "off" => Self::Disabled,
            _ => Self::Standard,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            Self::Standard => 0,
            Self::Sensitive => 1,
            Self::Disabled => 2,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::Sensitive,
            2 => Self::Disabled,
            _ => Self::Standard,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "snake_case")]
pub enum ReaderResizeFilter {
    /// Sharp lines (default): ideal for clean monochrome linework & color pages.
    #[default]
    Lanczos3,
    /// Anti-moiré / smooth screentone: suppresses ringing and halftone moiré patterns.
    Mitchell,
    /// Balanced natural: crisp yet smooth with fast SIMD throughput.
    CatmullRom,
}

impl ReaderResizeFilter {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Lanczos3 => "lanczos3",
            Self::Mitchell => "mitchell",
            Self::CatmullRom => "catmull_rom",
        }
    }

    pub fn from_str_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "mitchell" => Self::Mitchell,
            "catmull_rom" | "catmullrom" | "bicubic" => Self::CatmullRom,
            _ => Self::Lanczos3,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            Self::Lanczos3 => 0,
            Self::Mitchell => 1,
            Self::CatmullRom => 2,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::Mitchell,
            2 => Self::CatmullRom,
            _ => Self::Lanczos3,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum ReaderSharpenLevel {
    #[default]
    Off,
    Light,
    Medium,
}

impl ReaderSharpenLevel {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Off => "off",
            Self::Light => "light",
            Self::Medium => "medium",
        }
    }

    pub fn from_str_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "light" | "low" => Self::Light,
            "medium" | "med" | "normal" => Self::Medium,
            _ => Self::Off,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            Self::Off => 0,
            Self::Light => 1,
            Self::Medium => 2,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::Light,
            2 => Self::Medium,
            _ => Self::Off,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize, Default)]
#[serde(rename_all = "lowercase")]
pub enum RendererBackend {
    /// Low-memory CPU dirty-region renderer (`winit-software`, default).
    #[default]
    Software,
    /// Hardware-accelerated OpenGL renderer (`winit-femtovg`, takes effect on restart).
    Gpu,
}

impl RendererBackend {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Software => "software",
            Self::Gpu => "gpu",
        }
    }

    pub fn from_str_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "gpu" | "femtovg" | "winit-femtovg" => Self::Gpu,
            _ => Self::Software,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            Self::Software => 0,
            Self::Gpu => 1,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::Gpu,
            _ => Self::Software,
        }
    }

    pub fn slint_backend_env(self) -> &'static str {
        match self {
            Self::Software => "winit-software",
            Self::Gpu => "winit-femtovg",
        }
    }
}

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
    #[default]
    Standard,
    PreferJapanese,
}

impl TitleDisplayMode {
    pub fn as_str(self) -> &'static str {
        match self {
            Self::Standard => "standard",
            Self::PreferJapanese => "prefer_japanese",
        }
    }

    pub fn from_str_db(s: &str) -> Self {
        match s.trim().to_ascii_lowercase().as_str() {
            "prefer_japanese" | "jp" | "japanese" => Self::PreferJapanese,
            _ => Self::Standard,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            Self::Standard => 0,
            Self::PreferJapanese => 1,
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::PreferJapanese,
            _ => Self::Standard,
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
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum LibraryScope {
    #[default]
    All,
    Collection(i64),
    RecentRead,
    UnmatchedMeta,
    NotFoundOnNhentai,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TaxonomyCategory {
    #[default]
    Tags,
    Artists,
    Groups,
    Parodies,
    Characters,
    Languages,
    Categories,
}

impl TaxonomyCategory {
    pub fn display_zh(self) -> &'static str {
        match self {
            Self::Tags => "標籤 (Tags)",
            Self::Artists => "作者 (Artists)",
            Self::Groups => "社團 (Groups)",
            Self::Parodies => "原作 (Parodies)",
            Self::Characters => "角色 (Characters)",
            Self::Languages => "語言 (Languages)",
            Self::Categories => "分類 (Categories)",
        }
    }

    pub fn from_index(idx: i32) -> Self {
        match idx {
            1 => Self::Artists,
            2 => Self::Groups,
            3 => Self::Parodies,
            4 => Self::Characters,
            5 => Self::Languages,
            6 => Self::Categories,
            _ => Self::Tags,
        }
    }

    pub fn to_index(self) -> i32 {
        match self {
            Self::Tags => 0,
            Self::Artists => 1,
            Self::Groups => 2,
            Self::Parodies => 3,
            Self::Characters => 4,
            Self::Languages => 5,
            Self::Categories => 6,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum TaxonomySort {
    #[default]
    Popular,
    Alpha,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct CustomMetadataSource {
    pub id: i64,
    pub name: String,
    pub search_url_template: String,
    pub api_key: String,
    pub enabled: bool,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct TagInput {
    pub namespace: TagNamespace,
    pub name: String,
    pub name_zh: Option<String>,
}

impl TagInput {
    pub fn new(namespace: TagNamespace, name: impl Into<String>) -> Self {
        Self {
            namespace,
            name: name.into().trim().to_ascii_lowercase(),
            name_zh: None,
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Tag {
    pub id: i64,
    pub namespace: TagNamespace,
    pub name: String,
    pub name_zh: String,
    pub book_count: i64,
}

impl Tag {
    pub fn display_label(&self) -> &str {
        if self.name_zh.is_empty() {
            &self.name
        } else {
            &self.name_zh
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookSummary {
    pub id: i64,
    pub title: String,
    pub title_jp: String,
    pub file_format: BookFormat,
    pub page_count: u32,
    pub language_badge: String,
    pub thumb_rel_path: String,
    pub rating: u8,
    pub last_read_page: u32,
    pub is_favorited: bool,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct BookDetail {
    pub id: i64,
    pub file_path: String,
    pub file_format: BookFormat,
    pub file_size: u64,
    pub raw_filename: String,
    pub title: String,
    pub title_jp: String,
    pub page_count: u32,
    pub cover_sha1: String,
    pub thumb_rel_path: String,
    pub language_badge: String,
    pub rating: u8,
    pub last_read_page: u32,
    pub last_read_at: Option<i64>,
    pub metadata_status: MetadataStatus,
    pub nh_not_found: bool,
    pub source_url: String,
    pub imported_at: i64,
    pub tags: Vec<Tag>,
    pub collection_ids: Vec<i64>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Collection {
    pub id: i64,
    pub name: String,
    pub book_count: i64,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryRoot {
    pub id: i64,
    pub path: String,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct LibraryStats {
    pub total_books: i64,
    pub unmatched_books: i64,
    pub pending_unmatched_books: i64,
    pub not_found_books: i64,
    pub recent_books: i64,
    pub total_tags: i64,
}

#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct AppSettings {
    // Tab 1: Library & Scan
    pub auto_scan_on_startup: bool,

    // Tab 2: Appearance & Thumbnail Quality
    pub card_density: CardDensity,
    pub cover_fit: CoverFit,
    pub default_sort_order: SortOrder,
    pub title_display_mode: TitleDisplayMode,
    pub thumb_quality: ThumbQualityPreset,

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

    // Tab 4: Metadata & Network
    pub offline_db_path: String,
    pub eh_translation_path: String,
    pub nhentai_api_key: String,
    pub proxy_mode: ProxyMode,
    pub proxy_url: String,
    pub batch_interval_preset: BatchIntervalPreset,
    pub auto_fallback_ehentai: bool,
}

impl Default for AppSettings {
    fn default() -> Self {
        Self {
            auto_scan_on_startup: false,
            card_density: CardDensity::Standard,
            cover_fit: CoverFit::Cover,
            default_sort_order: SortOrder::ImportedDesc,
            title_display_mode: TitleDisplayMode::Standard,
            thumb_quality: ThumbQualityPreset::StandardHd,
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
            offline_db_path: String::new(),
            eh_translation_path: String::new(),
            nhentai_api_key: String::new(),
            proxy_mode: ProxyMode::System,
            proxy_url: String::new(),
            batch_interval_preset: BatchIntervalPreset::Standard,
            auto_fallback_ehentai: true,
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
}
