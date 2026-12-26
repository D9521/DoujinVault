//! Pure-Rust `.epub` comic container (`zip` + `roxmltree`, zero browser engine).
//!
//! Reads `META-INF/container.xml` -> `.opf` metadata + manifest + spine order ->
//! resolves `<img src>` / `<image xlink:href>` references inside spine XHTML files.
//! Falls back to natural-sorted in-archive images if EPUB structure is malformed
//! or contains no spine image references.

use crate::archive::natural_sort::{
    is_supported_image_ext, is_valid_archive_image_entry, natural_cmp,
};
use crate::archive::{
    BookContainer, EmbeddedMeta, MAX_ARCHIVE_PAGE_BYTES, PagePayload, map_zip_open_error,
    read_zip_entry_capped,
};
use crate::error::ArchiveError;
use crate::model::BookFormat;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::BufReader;
use std::path::Path;
use zip::ZipArchive;

const MAX_EPUB_XML_BYTES: usize = 4 * 1024 * 1024;
const MAX_EPUB_SPINE_XHTML_TOTAL_BYTES: usize = 32 * 1024 * 1024;

pub struct EpubContainer {
    archive: ZipArchive<BufReader<File>>,
    page_indices: Vec<usize>,
    embedded_meta: Option<EmbeddedMeta>,
}

impl EpubContainer {
    pub fn open(path: &Path) -> Result<Self, ArchiveError> {
        let file = File::open(path)?;
        let mut archive = ZipArchive::new(BufReader::new(file))
            .map_err(|e| ArchiveError::CorruptArchive(e.to_string()))?;

        // Build lookup map: normalized lowercase path -> zip entry index
        let mut entry_map: HashMap<String, usize> = HashMap::with_capacity(archive.len());
        let mut all_images: Vec<(String, usize)> = Vec::new();
        for idx in 0..archive.len() {
            if let Ok(entry) = archive.by_index_raw(idx) {
                if entry.is_dir() {
                    continue;
                }
                let Ok(raw) = entry.name().map(|n| n.into_owned()) else {
                    continue;
                };
                let norm = normalize_zip_path(&raw).to_ascii_lowercase();
                entry_map.insert(norm, idx);
                if is_valid_archive_image_entry(&raw) {
                    all_images.push((raw, idx));
                }
            }
        }

        let (spine_pages, embedded_meta) = parse_epub_spine_and_meta(&mut archive, &entry_map);

        let page_indices = if !spine_pages.is_empty() {
            spine_pages
        } else {
            all_images.sort_by(|(a, _), (b, _)| natural_cmp(a, b));
            all_images.into_iter().map(|(_, idx)| idx).collect()
        };

        if page_indices.is_empty() {
            return Err(ArchiveError::EmptyBook(path.display().to_string()));
        }

        Ok(Self {
            archive,
            page_indices,
            embedded_meta,
        })
    }

    fn read_entry_bytes(&mut self, index: usize) -> Result<Vec<u8>, ArchiveError> {
        let count = self.page_indices.len();
        let entry_idx = *self
            .page_indices
            .get(index)
            .ok_or(ArchiveError::PageOutOfBounds { index, count })?;
        let entry = self
            .archive
            .by_index(entry_idx)
            .map_err(map_zip_open_error)?;
        let size_hint = entry.size();
        read_zip_entry_capped(entry, MAX_ARCHIVE_PAGE_BYTES, size_hint, "EPUB 頁面")
    }
}

impl BookContainer for EpubContainer {
    fn format(&self) -> BookFormat {
        BookFormat::Epub
    }

    fn page_count(&self) -> usize {
        self.page_indices.len()
    }

    fn cover_payload(&mut self, _target_width: u32) -> Result<PagePayload, ArchiveError> {
        self.read_entry_bytes(0).map(PagePayload::Encoded)
    }

    fn load_page(
        &mut self,
        index: usize,
        _target_width: u32,
        _target_height: u32,
    ) -> Result<PagePayload, ArchiveError> {
        self.read_entry_bytes(index).map(PagePayload::Encoded)
    }

    fn embedded_metadata(&self) -> Option<EmbeddedMeta> {
        self.embedded_meta.clone()
    }
}

fn read_zip_text(
    archive: &mut ZipArchive<BufReader<File>>,
    entry_map: &HashMap<String, usize>,
    path: &str,
) -> Option<String> {
    let key = normalize_zip_path(path).to_ascii_lowercase();
    let idx = *entry_map.get(&key)?;
    let entry = archive.by_index(idx).ok()?;
    let size_hint = entry.size();
    let bytes = read_zip_entry_capped(entry, MAX_EPUB_XML_BYTES, size_hint, "EPUB XML").ok()?;
    String::from_utf8(bytes).ok()
}

fn build_opf_manifest<'a>(
    opf_doc: &'a roxmltree::Document<'a>,
    opf_dir: &str,
) -> HashMap<&'a str, (String, String)> {
    let mut manifest = HashMap::new();
    for node in opf_doc.descendants() {
        if !node.has_tag_name("item") {
            continue;
        }
        let (Some(id), Some(href)) = (node.attribute("id"), node.attribute("href")) else {
            continue;
        };
        let resolved = resolve_relative_path(opf_dir, &percent_decode(href));
        let media_type = node.attribute("media-type").unwrap_or("").to_string();
        manifest.insert(id, (resolved, media_type));
    }
    manifest
}

fn push_resolved_image_entry(
    entry_map: &HashMap<String, usize>,
    resolved_path: &str,
    seen: &mut HashSet<usize>,
    page_indices: &mut Vec<usize>,
) {
    let key = resolved_path.to_ascii_lowercase();
    let Some(&idx) = entry_map.get(&key) else {
        return;
    };
    if seen.insert(idx) {
        page_indices.push(idx);
    }
}

fn collect_xhtml_image_pages(
    archive: &mut ZipArchive<BufReader<File>>,
    entry_map: &HashMap<String, usize>,
    item_path: &str,
    total_xhtml_bytes: &mut usize,
    seen: &mut HashSet<usize>,
    page_indices: &mut Vec<usize>,
) {
    if *total_xhtml_bytes >= MAX_EPUB_SPINE_XHTML_TOTAL_BYTES {
        return;
    }
    let Some(xhtml) = read_zip_text(archive, entry_map, item_path) else {
        return;
    };
    *total_xhtml_bytes = total_xhtml_bytes.saturating_add(xhtml.len());
    let xhtml_dir = parent_dir(item_path);
    for img_ref in extract_image_refs_from_xhtml(&xhtml) {
        let resolved = resolve_relative_path(&xhtml_dir, &percent_decode(&img_ref));
        if is_supported_image_ext(&resolved) {
            push_resolved_image_entry(entry_map, &resolved, seen, page_indices);
        }
    }
}

fn parse_epub_spine_and_meta(
    archive: &mut ZipArchive<BufReader<File>>,
    entry_map: &HashMap<String, usize>,
) -> (Vec<usize>, Option<EmbeddedMeta>) {
    let Some(container_xml) = read_zip_text(archive, entry_map, "META-INF/container.xml") else {
        return (Vec::new(), None);
    };
    let Some(opf_path) = extract_opf_path(&container_xml) else {
        return (Vec::new(), None);
    };
    let Some(opf_xml) = read_zip_text(archive, entry_map, &opf_path) else {
        return (Vec::new(), None);
    };
    let Ok(opf_doc) = roxmltree::Document::parse(&opf_xml) else {
        return (Vec::new(), None);
    };

    let opf_dir = parent_dir(&opf_path);
    let meta = extract_opf_metadata(&opf_doc);
    let manifest = build_opf_manifest(&opf_doc, &opf_dir);

    let mut page_indices: Vec<usize> = Vec::new();
    let mut seen: HashSet<usize> = HashSet::new();
    let mut total_xhtml_bytes = 0usize;

    for node in opf_doc.descendants() {
        if !node.has_tag_name("itemref") {
            continue;
        }
        let Some(idref) = node.attribute("idref") else {
            continue;
        };
        let Some((item_path, media_type)) = manifest.get(idref) else {
            continue;
        };
        let is_direct_img = is_supported_image_ext(item_path)
            || (media_type.starts_with("image/") && !media_type.contains("svg"));
        if is_direct_img {
            push_resolved_image_entry(entry_map, item_path, &mut seen, &mut page_indices);
        } else {
            collect_xhtml_image_pages(
                archive,
                entry_map,
                item_path,
                &mut total_xhtml_bytes,
                &mut seen,
                &mut page_indices,
            );
        }
    }

    (page_indices, meta)
}

fn extract_opf_path(container_xml: &str) -> Option<String> {
    let doc = roxmltree::Document::parse(container_xml).ok()?;
    for node in doc.descendants() {
        if node.has_tag_name("rootfile")
            && let Some(full_path) = node.attribute("full-path")
        {
            return Some(normalize_zip_path(&percent_decode(full_path)));
        }
    }
    None
}

fn extract_opf_metadata(doc: &roxmltree::Document<'_>) -> Option<EmbeddedMeta> {
    let mut meta = EmbeddedMeta::default();
    let mut found_any = false;

    for node in doc.descendants() {
        if !node.is_element() {
            continue;
        }
        let local = node.tag_name().name();
        let text = node.text().map(str::trim).unwrap_or("");
        if text.is_empty() {
            continue;
        }
        match local {
            "title" if meta.title.is_none() => {
                meta.title = Some(text.to_string());
                found_any = true;
            }
            "creator" => {
                meta.creators.push(text.to_string());
                found_any = true;
            }
            "language" if meta.language.is_none() => {
                meta.language = Some(text.to_string());
                found_any = true;
            }
            "subject" => {
                meta.subjects.push(text.to_string());
                found_any = true;
            }
            _ => {}
        }
    }

    found_any.then_some(meta)
}

fn extract_element_image_ref(node: roxmltree::Node<'_, '_>) -> Option<String> {
    if !node.is_element() {
        return None;
    }
    match node.tag_name().name() {
        "img" => node.attribute("src").map(|s| s.trim().to_string()),
        "image" => node
            .attributes()
            .find(|a| a.name() == "href")
            .map(|a| a.value().trim().to_string()),
        _ => None,
    }
}

fn extract_image_refs_from_xhtml(xhtml: &str) -> Vec<String> {
    if let Ok(doc) = roxmltree::Document::parse(xhtml) {
        let refs: Vec<String> = doc
            .descendants()
            .filter_map(extract_element_image_ref)
            .collect();
        if !refs.is_empty() {
            return refs;
        }
    }

    // Lenient fallback for non-strict HTML5 spine documents
    scan_attr_values(xhtml, "src")
        .into_iter()
        .chain(scan_attr_values(xhtml, "href"))
        .filter(|v| is_supported_image_ext(v))
        .collect()
}

fn scan_attr_values(html: &str, attr_name: &str) -> Vec<String> {
    let mut results = Vec::new();
    let needle = format!("{attr_name}=");
    let mut rest = html;
    while let Some(pos) = rest.find(&needle) {
        rest = &rest[pos + needle.len()..];
        let trimmed = rest.trim_start();
        let Some(quote) = trimmed.chars().next().filter(|&c| c == '"' || c == '\'') else {
            continue;
        };
        let after_quote = &trimmed[1..];
        if let Some(end) = after_quote.find(quote) {
            results.push(after_quote[..end].trim().to_string());
            rest = &after_quote[end + 1..];
        } else {
            break;
        }
    }
    results
}

fn parent_dir(path: &str) -> String {
    match path.rfind('/') {
        Some(idx) => path[..idx].to_string(),
        None => String::new(),
    }
}

fn resolve_relative_path(base_dir: &str, rel: &str) -> String {
    let rel_clean = rel.split('#').next().unwrap_or(rel);
    let combined = if rel_clean.starts_with('/') || base_dir.is_empty() {
        rel_clean.trim_start_matches('/').to_string()
    } else {
        format!("{base_dir}/{rel_clean}")
    };
    normalize_zip_path(&combined)
}

fn normalize_zip_path(path: &str) -> String {
    let mut parts: Vec<&str> = Vec::new();
    for seg in path.split(['/', '\\']) {
        match seg {
            "" | "." => {}
            ".." => {
                parts.pop();
            }
            s => parts.push(s),
        }
    }
    parts.join("/")
}

fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out = Vec::with_capacity(bytes.len());
    let mut i = 0;
    while i < bytes.len() {
        if bytes[i] == b'%'
            && i + 2 < bytes.len()
            && let (Some(hi), Some(lo)) = (hex_val(bytes[i + 1]), hex_val(bytes[i + 2]))
        {
            out.push((hi << 4) | lo);
            i += 3;
            continue;
        }
        out.push(bytes[i]);
        i += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

fn hex_val(b: u8) -> Option<u8> {
    match b {
        b'0'..=b'9' => Some(b - b'0'),
        b'a'..=b'f' => Some(b - b'a' + 10),
        b'A'..=b'F' => Some(b - b'A' + 10),
        _ => None,
    }
}
