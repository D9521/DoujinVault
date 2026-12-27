//! Core domain enums: book formats, tag namespaces, metadata status, library scopes, and taxonomy.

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
    Dir,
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
            Self::Dir => "dir",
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
            Self::Dir => "DIR",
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

    pub fn from_str_db(raw: &str) -> Option<Self> {
        match raw.trim().to_ascii_lowercase().as_str() {
            "dir" | "folder" => Some(Self::Dir),
            other => Self::from_extension(other),
        }
    }

    pub fn from_path(path: &Path) -> Option<Self> {
        if path.is_dir() {
            return Some(Self::Dir);
        }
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
