//! Pure-Rust `.epub` comic container (`zip` + `roxmltree`, zero browser engine).
//!
//! Reads `META-INF/container.xml` -> `.opf` metadata + manifest + spine order ->
//! resolves `<img src>` / `<image xlink:href>` references inside spine XHTML files.
//! Falls back to natural-sorted in-archive images if EPUB structure is malformed
//! or contains no spine image references.

use crate::archive::natural_sort::{
    is_supported_image_ext, is_valid_archive_image_entry, natural_cmp,
};
use crate::archive::{BookContainer, EmbeddedMeta, PagePayload};
use crate::error::ArchiveError;
use crate::model::BookFormat;
use std::collections::{HashMap, HashSet};
use std::fs::File;
use std::io::{BufReader, Read};
use std::path::Path;
use zip::ZipArchive;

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
        let mut entry = self
            .archive
            .by_index(entry_idx)
            .map_err(|e| ArchiveError::CorruptArchive(e.to_string()))?;
        let cap = usize::try_from(entry.size()).unwrap_or(0).min(64 * 1024 * 1024);
        let mut buf = Vec::with_capacity(cap);
        entry.read_to_end(&mut buf)?;
        Ok(buf)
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
    let mut entry = archive.by_index(idx).ok()?;
    let mut text = String::new();
    entry.read_to_string(&mut text).ok()?;
    Some(text)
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

    // Map manifest id -> (resolved_path, media_type)
    let mut manifest: HashMap<&str, (String, String)> = HashMap::new();
    for node in opf_doc.descendants() {
        if node.has_tag_name("item")
            && let (Some(id), Some(href)) = (node.attribute("id"), node.attribute("href"))
        {
            let resolved = resolve_relative_path(&opf_dir, &percent_decode(href));
            let media_type = node.attribute("media-type").unwrap_or("").to_string();
            manifest.insert(id, (resolved, media_type));
        }
    }

    let mut page_indices: Vec<usize> = Vec::new();
    let mut seen: HashSet<usize> = HashSet::new();

    // Traverse <spine><itemref idref="..."/></spine> in exact reading order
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

        if is_supported_image_ext(item_path)
            || (media_type.starts_with("image/") && !media_type.contains("svg"))
        {
            let key = item_path.to_ascii_lowercase();
            if let Some(&idx) = entry_map.get(&key)
                && seen.insert(idx)
            {
                page_indices.push(idx);
            }
            continue;
        }

        if let Some(xhtml) = read_zip_text(archive, entry_map, item_path) {
            let xhtml_dir = parent_dir(item_path);
            for img_ref in extract_image_refs_from_xhtml(&xhtml) {
                let resolved = resolve_relative_path(&xhtml_dir, &percent_decode(&img_ref));
                if !is_supported_image_ext(&resolved) {
                    continue;
                }
                let key = resolved.to_ascii_lowercase();
                if let Some(&idx) = entry_map.get(&key)
                    && seen.insert(idx)
                {
                    page_indices.push(idx);
                }
            }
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

fn extract_image_refs_from_xhtml(xhtml: &str) -> Vec<String> {
    if let Ok(doc) = roxmltree::Document::parse(xhtml) {
        let mut refs = Vec::new();
        for node in doc.descendants() {
            if !node.is_element() {
                continue;
            }
            match node.tag_name().name() {
                "img" => {
                    if let Some(src) = node.attribute("src") {
                        refs.push(src.trim().to_string());
                    }
                }
                "image" => {
                    // Handles both SVG `<image xlink:href="...">` and `<image href="...">`
                    for attr in node.attributes() {
                        if attr.name() == "href" {
                            refs.push(attr.value().trim().to_string());
                            break;
                        }
                    }
                }
                _ => {}
            }
        }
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
