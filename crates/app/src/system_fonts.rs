//! Installed system & per-user font enumeration aligned with Slint 1.19's `fontique`
//! DirectWrite font collection (`C:\Windows\Fonts` + `%LOCALAPPDATA%\Microsoft\Windows\Fonts`).

use std::collections::HashSet;

const MAX_ENUMERATED_FAMILIES: usize = 4096;

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct InstalledFontFamily {
    /// Canonical family name passed directly to Slint `font-family` (aligned with DirectWrite / fontique).
    pub family: String,
    /// Optional CJK localized display name (e.g. `微軟正黑體`, `更紗黑體 UI TC`) when distinct from `family`.
    pub localized_name: String,
    /// Lowercased searchable text combining canonical name, all localized DirectWrite names, and CJK aliases.
    pub search_blob: String,
}

impl InstalledFontFamily {
    pub fn from_locale_names(locale_names: &[(String, String)]) -> Option<Self> {
        let valid: Vec<(&str, &str)> = locale_names
            .iter()
            .filter_map(|(loc, raw)| {
                let name = raw.trim();
                if name.is_empty() || name.starts_with('@') {
                    return None;
                }
                Some((loc.as_str(), name))
            })
            .collect();
        if valid.is_empty() {
            return None;
        }

        let family = pick_canonical_family(&valid).to_string();
        let localized_name = pick_localized_name(&valid, &family).unwrap_or_default();
        let search_blob = build_search_blob(&family, &valid);

        Some(Self {
            family,
            localized_name,
            search_blob,
        })
    }
}

fn pick_canonical_family<'a>(valid: &[(&'a str, &'a str)]) -> &'a str {
    if let Some((_, name)) = valid
        .iter()
        .find(|(loc, _)| loc.eq_ignore_ascii_case("en-us"))
    {
        return name;
    }
    if let Some((_, name)) = valid
        .iter()
        .find(|(loc, _)| loc.to_ascii_lowercase().starts_with("en"))
    {
        return name;
    }
    if let Some((_, name)) = valid.iter().find(|(_, name)| name.is_ascii()) {
        return name;
    }
    valid.first().map_or("", |(_, name)| *name)
}

fn pick_localized_name(valid: &[(&str, &str)], canonical: &str) -> Option<String> {
    const PREFERRED_LOCALES: &[&str] = &[
        "zh-tw", "zh-hk", "zh-hant", "zh-mo", "zh-cn", "zh-hans", "zh-sg", "ja-jp", "ja",
    ];
    for pref in PREFERRED_LOCALES {
        if let Some((_, name)) = valid.iter().find(|(loc, name)| {
            loc.eq_ignore_ascii_case(pref) && !name.eq_ignore_ascii_case(canonical)
        }) {
            return Some((*name).to_string());
        }
    }
    valid
        .iter()
        .find(|(_, name)| !name.is_ascii() && !name.eq_ignore_ascii_case(canonical))
        .map(|(_, name)| (*name).to_string())
}

fn build_search_blob(canonical: &str, valid: &[(&str, &str)]) -> String {
    let mut parts: Vec<String> = Vec::with_capacity(valid.len() + 2);
    parts.push(canonical.to_lowercase());
    for (_, name) in valid {
        let low = name.to_lowercase();
        if !parts.contains(&low) {
            parts.push(low);
        }
    }

    let canon_low = canonical.to_ascii_lowercase();
    const EXTRA_ALIASES: &[(&str, &str)] = &[
        ("sarasa", "更紗 更纱 更紗黑體 更纱黑体"),
        ("maple", "楓 枫 楓葉 枫叶"),
        ("microsoft jhenghei", "微軟正黑體 微软正黑体 正黑"),
        ("microsoft yahei", "微軟雅黑 微软雅黑 雅黑"),
        ("yu gothic", "游ゴシック 游黑體 游黑体"),
        ("dengxian", "等線 等线"),
        ("noto sans", "思源黑體 思源黑体"),
        ("noto serif", "思源宋體 思源宋体"),
        ("source han sans", "思源黑體 思源黑体"),
        ("source han serif", "思源宋體 思源宋体"),
        ("lxgw", "霞鶩 霞鹜 文楷"),
        ("dfkai", "標楷體 标楷体"),
        ("mingliu", "細明體 新細明體 细明体"),
        ("simsun", "宋體 宋体"),
        ("simhei", "黑體 黑体"),
        ("kaiti", "楷體 楷体"),
        ("fangsong", "仿宋"),
        ("pingfang", "蘋方 苹方"),
        ("harmonyos", "鴻蒙 鸿蒙"),
    ];
    for (needle, aliases) in EXTRA_ALIASES {
        if canon_low.contains(needle) {
            parts.push((*aliases).to_string());
        }
    }
    parts.join(" ")
}

/// Filter enumerated font families using whitespace-separated case-insensitive tokens
/// matched against canonical name, DirectWrite localized names, and CJK aliases.
pub fn filter_installed_fonts<'a>(
    fonts: &'a [InstalledFontFamily],
    query: &str,
) -> Vec<&'a InstalledFontFamily> {
    let tokens: Vec<String> = query
        .split_whitespace()
        .map(str::to_lowercase)
        .filter(|t| !t.is_empty())
        .collect();
    if tokens.is_empty() {
        return fonts.iter().collect();
    }
    fonts
        .iter()
        .filter(|font| tokens.iter().all(|tok| font.search_blob.contains(tok)))
        .collect()
}

fn finalize_font_list(raw: Vec<InstalledFontFamily>) -> Vec<InstalledFontFamily> {
    let mut seen = HashSet::with_capacity(raw.len());
    let mut out = Vec::with_capacity(raw.len());
    for entry in raw {
        let key = entry.family.to_ascii_lowercase();
        if !key.is_empty() && seen.insert(key) {
            out.push(entry);
        }
    }
    out.sort_by_key(|f| f.family.to_ascii_lowercase());
    out
}

/// Enumerate all installed font families available to DirectWrite / Slint (both system
/// `C:\Windows\Fonts` and per-user `%LOCALAPPDATA%\Microsoft\Windows\Fonts`), filtered
/// to exclude `@`-prefixed vertical fonts, deduplicated, and sorted alphabetically.
pub fn enumerate_installed_fonts() -> Vec<InstalledFontFamily> {
    let raw = imp::enumerate_platform_fonts();
    finalize_font_list(raw)
}

#[cfg(windows)]
mod imp {
    use super::{InstalledFontFamily, MAX_ENUMERATED_FAMILIES};
    use windows::Win32::Graphics::DirectWrite::{
        DWRITE_FACTORY_TYPE_SHARED, DWriteCreateFactory, IDWriteFactory, IDWriteFontCollection,
        IDWriteLocalizedStrings,
    };

    fn read_localized_string_pair(
        strings: &IDWriteLocalizedStrings,
        index: u32,
    ) -> Option<(String, String)> {
        // SAFETY: `index < strings.GetCount()` and buffers are sized from DirectWrite length queries + NUL.
        unsafe {
            let name_len = strings.GetStringLength(index).ok()? as usize;
            if name_len == 0 || name_len > 512 {
                return None;
            }
            let mut name_buf = vec![0u16; name_len + 1];
            strings.GetString(index, &mut name_buf).ok()?;
            if name_buf.last() == Some(&0) {
                name_buf.pop();
            }
            let name = String::from_utf16_lossy(&name_buf);

            let locale = match strings.GetLocaleNameLength(index) {
                Ok(loc_len) if loc_len > 0 && loc_len <= 128 => {
                    let mut loc_buf = vec![0u16; loc_len as usize + 1];
                    if strings.GetLocaleName(index, &mut loc_buf).is_ok() {
                        if loc_buf.last() == Some(&0) {
                            loc_buf.pop();
                        }
                        String::from_utf16_lossy(&loc_buf)
                    } else {
                        String::new()
                    }
                }
                _ => String::new(),
            };
            Some((locale, name))
        }
    }

    pub fn enumerate_platform_fonts() -> Vec<InstalledFontFamily> {
        // SAFETY: Standard read-only DirectWrite `GetSystemFontCollection` query on Windows.
        // Matches Slint 1.19 (`fontique::backend::dwrite`) and covers both system and per-user fonts.
        let collection: Option<IDWriteFontCollection> = unsafe {
            let Ok(factory) = DWriteCreateFactory::<IDWriteFactory>(DWRITE_FACTORY_TYPE_SHARED)
            else {
                return Vec::new();
            };
            let mut col = None;
            if factory.GetSystemFontCollection(&mut col, false).is_err() {
                return Vec::new();
            }
            col
        };
        let Some(collection) = collection else {
            return Vec::new();
        };

        // SAFETY: `collection` is a valid DirectWrite system font collection COM object.
        let count = unsafe { collection.GetFontFamilyCount() }.min(MAX_ENUMERATED_FAMILIES as u32);
        let mut results = Vec::with_capacity(count as usize);

        for idx in 0..count {
            // SAFETY: `idx < count <= GetFontFamilyCount()`.
            let Ok(family) = (unsafe { collection.GetFontFamily(idx) }) else {
                continue;
            };
            // SAFETY: `family` is a valid `IDWriteFontFamily` COM object.
            let Ok(names) = (unsafe { family.GetFamilyNames() }) else {
                continue;
            };
            // SAFETY: `names` is a valid `IDWriteLocalizedStrings` COM object.
            let name_count = unsafe { names.GetCount() }.min(32);
            let mut pairs = Vec::with_capacity(name_count as usize);
            for ni in 0..name_count {
                if let Some(pair) = read_localized_string_pair(&names, ni) {
                    pairs.push(pair);
                }
            }
            if let Some(entry) = InstalledFontFamily::from_locale_names(&pairs) {
                results.push(entry);
            }
        }
        results
    }
}

#[cfg(not(windows))]
mod imp {
    use super::{InstalledFontFamily, MAX_ENUMERATED_FAMILIES};
    use std::process::Command;

    pub fn enumerate_platform_fonts() -> Vec<InstalledFontFamily> {
        let Ok(out) = Command::new("fc-list").args([":", "family"]).output() else {
            return Vec::new();
        };
        if !out.status.success() {
            return Vec::new();
        }
        let stdout = String::from_utf8_lossy(&out.stdout);
        let mut results = Vec::new();
        for line in stdout.lines().take(MAX_ENUMERATED_FAMILIES) {
            let pairs: Vec<(String, String)> = line
                .split(',')
                .map(|part| (String::new(), part.trim().to_string()))
                .filter(|(_, s)| !s.is_empty())
                .collect();
            if let Some(entry) = InstalledFontFamily::from_locale_names(&pairs) {
                results.push(entry);
            }
        }
        results
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn canonical_name_localized_alias_and_multi_token_filtering_work() {
        let sarasa = InstalledFontFamily::from_locale_names(&[
            ("zh-tw".to_string(), "更紗黑體 UI TC".to_string()),
            ("en-us".to_string(), "Sarasa UI TC".to_string()),
        ])
        .unwrap();
        assert_eq!(sarasa.family, "Sarasa UI TC");
        assert_eq!(sarasa.localized_name, "更紗黑體 UI TC");

        let maple = InstalledFontFamily::from_locale_names(&[(
            "en-us".to_string(),
            "Maple Mono NF CN".to_string(),
        )])
        .unwrap();
        assert_eq!(maple.family, "Maple Mono NF CN");
        assert!(maple.localized_name.is_empty());

        let vertical = InstalledFontFamily::from_locale_names(&[(
            "en-us".to_string(),
            "@Microsoft JhengHei".to_string(),
        )]);
        assert!(vertical.is_none());

        let list = finalize_font_list(vec![sarasa.clone(), maple.clone(), sarasa]);
        assert_eq!(list.len(), 2);
        assert_eq!(list[0].family, "Maple Mono NF CN");
        assert_eq!(list[1].family, "Sarasa UI TC");

        assert_eq!(filter_installed_fonts(&list, "更紗 tc").len(), 1);
        assert_eq!(filter_installed_fonts(&list, "SARASA ui").len(), 1);
        assert_eq!(filter_installed_fonts(&list, "maple cn").len(), 1);
        assert_eq!(filter_installed_fonts(&list, "").len(), 2);
        assert!(filter_installed_fonts(&list, "nonexistent_xyz").is_empty());
    }

    #[test]
    fn enumerates_real_system_fonts_without_vertical_or_duplicates() {
        let fonts = enumerate_installed_fonts();
        assert!(
            !fonts.is_empty(),
            "DirectWrite/system font enumeration must discover installed fonts"
        );
        assert!(
            fonts
                .iter()
                .all(|f| !f.family.starts_with('@') && !f.family.is_empty()),
            "vertical @-prefixed and empty font families must be excluded"
        );
        let mut unique = HashSet::new();
        for f in &fonts {
            assert!(
                unique.insert(f.family.to_ascii_lowercase()),
                "duplicate font family detected: {}",
                f.family
            );
        }
        for pair in fonts.windows(2) {
            assert!(
                pair[0].family.to_ascii_lowercase() <= pair[1].family.to_ascii_lowercase(),
                "fonts must be sorted alphabetically"
            );
        }
        #[cfg(windows)]
        {
            assert!(
                fonts
                    .iter()
                    .any(|f| f.family.eq_ignore_ascii_case("Segoe UI")),
                "Windows must enumerate Segoe UI"
            );
        }
    }
}
