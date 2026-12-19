//! Pure UI projection helpers: nhentai two-tone tag palette, multi-line tag wrapping,
//! taxonomy 4-column row chunking, and formatting utilities.

use crate::{CollectionItem, CollectionRowData, TagChipData, TagGroupData, TagRowData, TaxonomyRowData};
use doujinvault_core::model::{Tag, TagInput, TagNamespace, ViewMode};
use doujinvault_core::reader_nav::EdgeFeedback;
use slint::{Color, ModelRc, VecModel};

pub fn namespace_colors(ns: TagNamespace) -> (Color, Color) {
    match ns {
        TagNamespace::Parody => (
            Color::from_rgb_u8(0x32, 0x2A, 0x4D),
            Color::from_rgb_u8(0xD4, 0xC8, 0xFF),
        ),
        TagNamespace::Character => (
            Color::from_rgb_u8(0x1E, 0x3B, 0x46),
            Color::from_rgb_u8(0x9E, 0xE4, 0xF5),
        ),
        TagNamespace::Female => (
            Color::from_rgb_u8(0x4A, 0x25, 0x38),
            Color::from_rgb_u8(0xF9, 0xB8, 0xCE),
        ),
        TagNamespace::Male => (
            Color::from_rgb_u8(0x1F, 0x35, 0x50),
            Color::from_rgb_u8(0xA3, 0xCE, 0xF9),
        ),
        TagNamespace::Artist => (
            Color::from_rgb_u8(0x4A, 0x32, 0x20),
            Color::from_rgb_u8(0xF7, 0xC3, 0x91),
        ),
        TagNamespace::Group => (
            Color::from_rgb_u8(0x47, 0x3A, 0x1F),
            Color::from_rgb_u8(0xF2, 0xDA, 0x8C),
        ),
        TagNamespace::Language => (
            Color::from_rgb_u8(0x1E, 0x41, 0x30),
            Color::from_rgb_u8(0x9A, 0xE6, 0xBC),
        ),
        TagNamespace::Mixed | TagNamespace::Category | TagNamespace::Other => (
            Color::from_rgb_u8(0x31, 0x31, 0x3D),
            Color::from_rgb_u8(0xDD, 0xDD, 0xE8),
        ),
    }
}

pub fn empty_tag_chip() -> TagChipData {
    TagChipData {
        valid: false,
        namespace: slint::SharedString::new(),
        name: slint::SharedString::new(),
        label: slint::SharedString::new(),
        bg_color: Color::from_argb_u8(0, 0, 0, 0),
        fg_color: Color::from_argb_u8(0, 0, 0, 0),
        count: 0,
    }
}

pub fn tag_to_chip(t: &Tag) -> TagChipData {
    let (bg, fg) = namespace_colors(t.namespace);
    let label = if t.name_zh.is_empty() {
        t.name.clone()
    } else {
        t.name_zh.clone()
    };
    TagChipData {
        valid: true,
        namespace: t.namespace.as_str().into(),
        name: t.name.clone().into(),
        label: label.into(),
        bg_color: bg,
        fg_color: fg,
        count: t.book_count as i32,
    }
}

/// Group book tags in exact nhentai website order and wrap into multi-line rows
/// so books with 20-40+ tags never clip horizontally.
pub fn build_grouped_tags(tags: &[Tag]) -> Vec<TagGroupData> {
    let buckets: [(&str, &[TagNamespace]); 8] = [
        ("原作 Parodies", &[TagNamespace::Parody]),
        ("角色 Characters", &[TagNamespace::Character]),
        (
            "標籤 Tags",
            &[TagNamespace::Female, TagNamespace::Male, TagNamespace::Mixed],
        ),
        ("作者 Artists", &[TagNamespace::Artist]),
        ("社團 Groups", &[TagNamespace::Group]),
        ("語言 Languages", &[TagNamespace::Language]),
        ("分類 Categories", &[TagNamespace::Category]),
        ("其他 Other", &[TagNamespace::Other]),
    ];

    let mut groups = Vec::new();
    for (label, namespaces) in buckets {
        let chips: Vec<TagChipData> = tags
            .iter()
            .filter(|t| namespaces.contains(&t.namespace))
            .map(tag_to_chip)
            .collect();
        if chips.is_empty() {
            continue;
        }
        let wrapped_rows = wrap_chips_into_rows(chips, 54);
        groups.push(TagGroupData {
            group_label: label.into(),
            rows: ModelRc::new(VecModel::from(wrapped_rows)),
        });
    }
    groups
}

/// Greedily wrap chips into visual rows based on CJK/ASCII display width.
fn wrap_chips_into_rows(chips: Vec<TagChipData>, max_row_units: usize) -> Vec<TagRowData> {
    let mut rows = Vec::new();
    let mut current: Vec<TagChipData> = Vec::new();
    let mut used = 0usize;

    for chip in chips {
        let text_units: usize = chip
            .label
            .chars()
            .map(|c| if c.is_ascii() { 1 } else { 2 })
            .sum();
        let count_units = if chip.count > 0 { 5 } else { 0 };
        let chip_units = text_units + count_units + 5;

        if !current.is_empty() && used + chip_units > max_row_units {
            rows.push(TagRowData {
                tags: ModelRc::new(VecModel::from(std::mem::take(&mut current))),
            });
            used = 0;
        }
        used += chip_units;
        current.push(chip);
    }

    if !current.is_empty() {
        rows.push(TagRowData {
            tags: ModelRc::new(VecModel::from(current)),
        });
    }
    rows
}

/// Group draft `TagInput` items by explicit namespace for the visual Metadata & Tag Editor
/// with bilingual labels (`中文 (english)`) and 1-click remove buttons.
pub fn build_editor_tag_groups(tags: &[TagInput]) -> Vec<TagGroupData> {
    const ORDER: [TagNamespace; 10] = [
        TagNamespace::Artist,
        TagNamespace::Group,
        TagNamespace::Parody,
        TagNamespace::Character,
        TagNamespace::Female,
        TagNamespace::Male,
        TagNamespace::Mixed,
        TagNamespace::Language,
        TagNamespace::Category,
        TagNamespace::Other,
    ];

    let mut groups = Vec::new();
    for ns in ORDER {
        let (bg, fg) = namespace_colors(ns);
        let chips: Vec<TagChipData> = tags
            .iter()
            .filter(|t| t.namespace == ns && !t.name.trim().is_empty())
            .map(|t| {
                let zh = t.name_zh.as_deref().unwrap_or("").trim();
                let label = if !zh.is_empty() && !zh.eq_ignore_ascii_case(&t.name) {
                    format!("{zh} ({})", t.name)
                } else {
                    t.name.clone()
                };
                TagChipData {
                    valid: true,
                    namespace: ns.as_str().into(),
                    name: t.name.clone().into(),
                    label: label.into(),
                    bg_color: bg,
                    fg_color: fg,
                    count: 0,
                }
            })
            .collect();
        if chips.is_empty() {
            continue;
        }
        let wrapped_rows = wrap_chips_into_rows(chips, 68);
        groups.push(TagGroupData {
            group_label: format!("{}:", ns.display_zh()).into(),
            rows: ModelRc::new(VecModel::from(wrapped_rows)),
        });
    }
    groups
}

/// Build wrapped rows of clickable quick-add suggestion chips for the visual Metadata & Tag Editor.
pub fn build_editor_suggestion_rows(
    suggestions: &[Tag],
    selected_ns: TagNamespace,
) -> Vec<TagRowData> {
    let chips: Vec<TagChipData> = suggestions
        .iter()
        .map(|t| {
            let (bg, fg) = namespace_colors(t.namespace);
            let base = if !t.name_zh.is_empty() && !t.name_zh.eq_ignore_ascii_case(&t.name) {
                format!("{} ({})", t.name_zh, t.name)
            } else {
                t.name.clone()
            };
            let label = if t.namespace != selected_ns {
                format!("[{}] {base}", t.namespace.display_zh())
            } else {
                base
            };
            TagChipData {
                valid: true,
                namespace: t.namespace.as_str().into(),
                name: t.name.clone().into(),
                label: label.into(),
                bg_color: bg,
                fg_color: fg,
                count: 0,
            }
        })
        .collect();

    let mut rows = wrap_chips_into_rows(chips, 78);
    rows.truncate(2);
    rows
}

/// Greedily wrap collection toggle pills into rows fitting the 248px detail left column.
pub fn build_collection_rows(items: Vec<CollectionItem>) -> Vec<CollectionRowData> {
    let mut rows = Vec::new();
    let mut current: Vec<CollectionItem> = Vec::new();
    let mut used = 0usize;
    const MAX_UNITS: usize = 24;

    for item in items {
        let text_units: usize = item
            .name
            .chars()
            .map(|c| if c.is_ascii() { 1 } else { 2 })
            .sum();
        let pill_units = text_units + 4;
        if !current.is_empty() && used + pill_units > MAX_UNITS {
            rows.push(CollectionRowData {
                items: ModelRc::new(VecModel::from(std::mem::take(&mut current))),
            });
            used = 0;
        }
        used += pill_units;
        current.push(item);
    }

    if !current.is_empty() {
        rows.push(CollectionRowData {
            items: ModelRc::new(VecModel::from(current)),
        });
    }
    rows
}

/// Chunk taxonomy directory tags into 4-column rows for virtualized `ListView`.
pub fn build_taxonomy_rows(tags: &[Tag]) -> Vec<TaxonomyRowData> {
    let mut rows = Vec::with_capacity(tags.len().div_ceil(4));
    for (row_idx, chunk) in tags.chunks(4).enumerate() {
        let slot = |i: usize| -> TagChipData {
            chunk
                .get(i)
                .map(|t| {
                    let mut chip = tag_to_chip(t);
                    if !t.name_zh.is_empty() && t.name_zh != t.name {
                        chip.label = format!("{} ({})", t.name_zh, t.name).into();
                    }
                    chip
                })
                .unwrap_or_else(empty_tag_chip)
        };
        rows.push(TaxonomyRowData {
            row_index: row_idx as i32,
            t0: slot(0),
            t1: slot(1),
            t2: slot(2),
            t3: slot(3),
        });
    }
    rows
}

pub fn format_tag_token(ns: &str, name: &str) -> String {
    if name.contains(char::is_whitespace) {
        format!("{ns}:\"{name}\"")
    } else {
        format!("{ns}:{name}")
    }
}

pub fn format_bytes(bytes: u64) -> String {
    const MB: f64 = 1024.0 * 1024.0;
    const KB: f64 = 1024.0;
    if bytes as f64 >= MB {
        format!("{:.1} MB", bytes as f64 / MB)
    } else {
        format!("{:.0} KB", bytes as f64 / KB)
    }
}

pub fn format_unix_date(secs: i64) -> String {
    let days = secs.div_euclid(86_400);
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = (z - era * 146_097) as u64;
    let yoe = (doe - doe / 1460 + doe / 36524 - doe / 146_096) / 365;
    let y = (yoe as i64) + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let d = doy - (153 * mp + 2) / 5 + 1;
    let m = if mp < 10 { mp + 3 } else { mp - 9 };
    let year = if m <= 2 { y + 1 } else { y };
    format!("{year:04}-{m:02}-{d:02}")
}

pub fn mode_to_int(m: ViewMode) -> i32 {
    match m {
        ViewMode::FitWidth => 0,
        ViewMode::FitHeight => 1,
        ViewMode::DoublePageRtl => 2,
        ViewMode::VerticalStrip => 3,
    }
}

pub fn mode_from_int(i: i32) -> ViewMode {
    match i {
        1 => ViewMode::FitHeight,
        2 => ViewMode::DoublePageRtl,
        3 => ViewMode::VerticalStrip,
        _ => ViewMode::FitWidth,
    }
}

pub fn feedback_to_int(f: EdgeFeedback) -> i32 {
    match f {
        EdgeFeedback::None => 0,
        EdgeFeedback::BottomHint => 1,
        EdgeFeedback::TopHint => 2,
    }
}
