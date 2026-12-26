//! Reader viewing, navigation, resampling, and renderer backend enums.

use serde::{Deserialize, Serialize};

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
