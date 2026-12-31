//! Perceptual cover visual verification (128-bit gradient dHash+vHash + 4x4 RGB color grid)
//! and optional SauceNAO reverse image search ("以圖搜圖") for rescuing poorly named books.

use super::http::{
    MAX_JSON_BODY_BYTES, RateHost, enforce_host_rate_limit, is_cancelled, read_bounded_body,
};
use super::query::parse_online_reference;
use super::scoring::{has_hanzi, score_visual_verified};
use super::{FetchedMetadata, OnlineReference};
use crate::error::MetadataError;
use crate::model::BatchIntervalPreset;
use image::DynamicImage;
use image::imageops::FilterType;
use serde::Deserialize;
use std::io::{Cursor, Read};
use std::path::Path;
use std::sync::atomic::AtomicBool;

const MAX_LOCAL_COVER_BYTES: u64 = 16 * 1024 * 1024;
const MAX_REMOTE_THUMB_BYTES: u64 = 512 * 1024;
const MAX_VISUAL_CHECKS_PER_BOOK: usize = 8;
const SAUCENAO_MIN_SIMILARITY: f32 = 74.0;
const SAUCENAO_UPLOAD_MAX_WIDTH: u32 = 280;

/// Compact, resolution- and recompression-invariant visual fingerprint of a book cover.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CoverFingerprint {
    pub dhash_h: u64,
    pub dhash_v: u64,
    pub rgb_grid: [u8; 48],
    pub aspect_milli: u16,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct VisualMatchScore {
    pub hamming: u32,
    pub mean_rgb_diff: u8,
    pub aspect_compatible: bool,
    pub similarity: u8,
    pub is_strong_match: bool,
}

#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct SauceNaoHints {
    pub references: Vec<OnlineReference>,
    pub title_hints: Vec<String>,
    pub artist_hints: Vec<String>,
}

impl CoverFingerprint {
    pub fn from_dynamic_image(img: &DynamicImage) -> Self {
        let w = img.width().max(1);
        let h = img.height().max(1);
        let aspect_milli = ((u64::from(w) * 1000) / u64::from(h)).clamp(100, 10_000) as u16;

        // 9x8 grayscale for 64-bit horizontal gradient hash (dHash)
        let gray_h = img.resize_exact(9, 8, FilterType::Triangle).to_luma8();
        let mut dhash_h = 0u64;
        for y in 0..8u32 {
            for x in 0..8u32 {
                let left = gray_h.get_pixel(x, y).0[0];
                let right = gray_h.get_pixel(x + 1, y).0[0];
                if left > right {
                    dhash_h |= 1u64 << (y * 8 + x);
                }
            }
        }

        // 8x9 grayscale for 64-bit vertical gradient hash (vHash)
        let gray_v = img.resize_exact(8, 9, FilterType::Triangle).to_luma8();
        let mut dhash_v = 0u64;
        for y in 0..8u32 {
            for x in 0..8u32 {
                let top = gray_v.get_pixel(x, y).0[0];
                let bottom = gray_v.get_pixel(x, y + 1).0[0];
                if top > bottom {
                    dhash_v |= 1u64 << (y * 8 + x);
                }
            }
        }

        // 4x4 RGB average color grid (48 channels)
        let small_rgb = img.resize_exact(4, 4, FilterType::Triangle).to_rgb8();
        let mut rgb_grid = [0u8; 48];
        let raw = small_rgb.as_raw();
        let copy_len = raw.len().min(48);
        rgb_grid[..copy_len].copy_from_slice(&raw[..copy_len]);

        Self {
            dhash_h,
            dhash_v,
            rgb_grid,
            aspect_milli,
        }
    }

    pub fn from_bytes(bytes: &[u8]) -> Option<Self> {
        let img = image::load_from_memory(bytes).ok()?;
        Some(Self::from_dynamic_image(&img))
    }

    pub fn from_file(path: &Path) -> Option<Self> {
        let file = std::fs::File::open(path).ok()?;
        let mut buf = Vec::new();
        file.take(MAX_LOCAL_COVER_BYTES)
            .read_to_end(&mut buf)
            .ok()?;
        Self::from_bytes(&buf)
    }

    pub fn compare(&self, other: &Self) -> VisualMatchScore {
        let hamming = (self.dhash_h ^ other.dhash_h).count_ones()
            + (self.dhash_v ^ other.dhash_v).count_ones();
        let rgb_sum: u32 = self
            .rgb_grid
            .iter()
            .zip(other.rgb_grid.iter())
            .map(|(&a, &b)| u32::from(a.abs_diff(b)))
            .sum();
        let mean_rgb_diff = (rgb_sum / 48).min(255) as u8;

        let hi = u32::from(self.aspect_milli.max(other.aspect_milli));
        let lo = u32::from(self.aspect_milli.min(other.aspect_milli)).max(1);
        // Allow up to 1.38x aspect tolerance (e.g. slight crop or border trim)
        let aspect_compatible = hi * 100 <= lo * 138;

        let hash_sim = 100.0 * (1.0 - (hamming as f32 / 128.0));
        let color_sim = 100.0 * (1.0 - (f32::from(mean_rgb_diff) / 255.0));
        let similarity = (hash_sim * 0.72 + color_sim * 0.28)
            .round()
            .clamp(0.0, 100.0) as u8;

        let is_strong_match = aspect_compatible
            && ((hamming <= 20 && mean_rgb_diff <= 34)
                || (hamming <= 14 && mean_rgb_diff <= 46)
                || (hamming <= 26 && mean_rgb_diff <= 20));

        VisualMatchScore {
            hamming,
            mean_rgb_diff,
            aspect_compatible,
            similarity,
            is_strong_match,
        }
    }
}

/// Visually verify top page-compatible candidates by downloading their small cover thumbnails
/// and comparing perceptual fingerprints against `local_cover`.
/// Evaluates multiple candidates (up to 6) so Hanzi/Chinese editions of the same cover win.
pub(crate) fn verify_candidates_visually(
    agent: &ureq::Agent,
    local_cover: &CoverFingerprint,
    candidates: &mut [FetchedMetadata],
    local_pages: u32,
    local_lang: &str,
    cancel: Option<&AtomicBool>,
) -> usize {
    if candidates.is_empty() || is_cancelled(cancel) {
        return 0;
    }

    let mut indices: Vec<usize> = candidates
        .iter()
        .enumerate()
        .filter(|(_, c)| is_allowed_thumb_url(&c.cover_url))
        .filter(|(_, c)| {
            local_pages == 0 || c.page_count == 0 || local_pages.abs_diff(c.page_count) <= 10
        })
        .map(|(i, _)| i)
        .collect();

    // Prioritize higher text score, closer page count, and Hanzi-titled candidates
    // via an independent scalar key to guarantee a strict total order.
    indices.sort_by_key(|&idx| {
        candidates.get(idx).map_or(
            (std::cmp::Reverse(0u8), u32::MAX, std::cmp::Reverse(false)),
            |cand| {
                let has_hanzi = has_hanzi(&cand.title_jp) || has_hanzi(&cand.title);
                let page_diff = if local_pages > 0 && cand.page_count > 0 {
                    local_pages.abs_diff(cand.page_count)
                } else {
                    5
                };
                (
                    std::cmp::Reverse(cand.confidence),
                    page_diff,
                    std::cmp::Reverse(has_hanzi),
                )
            },
        )
    });

    let mut verified_hits = 0usize;
    for idx in indices.into_iter().take(MAX_VISUAL_CHECKS_PER_BOOK) {
        if is_cancelled(cancel) {
            break;
        }
        let Some(url) = candidates.get(idx).map(|c| c.cover_url.clone()) else {
            continue;
        };
        let Some(remote_fp) = fetch_remote_cover_fingerprint(agent, &url) else {
            continue;
        };
        let vis = local_cover.compare(&remote_fp);
        if vis.is_strong_match
            && let Some(cand) = candidates.get_mut(idx)
        {
            let boosted = score_visual_verified(cand, vis.similarity, local_pages, local_lang);
            cand.confidence = cand.confidence.max(boosted);
            cand.visual_verified = true;
            verified_hits += 1;
        }
    }
    verified_hits
}

fn is_allowed_thumb_url(url: &str) -> bool {
    let trimmed = url.trim();
    let Some(rest) = trimmed.strip_prefix("https://") else {
        return false;
    };
    let host = rest.split('/').next().unwrap_or("").to_ascii_lowercase();
    host == "nhentai.net"
        || host.ends_with(".nhentai.net")
        || host == "ehgt.org"
        || host.ends_with(".ehgt.org")
        || host == "e-hentai.org"
        || host.ends_with(".e-hentai.org")
        || host == "exhentai.org"
        || host.ends_with(".exhentai.org")
}

fn fetch_remote_cover_fingerprint(agent: &ureq::Agent, url: &str) -> Option<CoverFingerprint> {
    if !is_allowed_thumb_url(url) {
        return None;
    }
    let mut resp = agent.get(url).call().ok()?;
    let bytes = resp
        .body_mut()
        .with_config()
        .limit(MAX_REMOTE_THUMB_BYTES)
        .read_to_vec()
        .ok()?;
    CoverFingerprint::from_bytes(&bytes)
}

/// Optional reverse image search via SauceNAO (`https://saucenao.com/search.php`)
/// using the local cover thumbnail encoded as a small JPEG.
pub(crate) fn search_saucenao_by_cover(
    agent: &ureq::Agent,
    cover_path: &Path,
    api_key: &str,
    preset: BatchIntervalPreset,
    cancel: Option<&AtomicBool>,
) -> Result<SauceNaoHints, MetadataError> {
    let clean_key: String = api_key
        .trim()
        .chars()
        .filter(|c| !c.is_ascii_control())
        .collect();
    if clean_key.is_empty() {
        return Ok(SauceNaoHints::default());
    }
    let jpeg_bytes = encode_compact_jpeg(cover_path)?;

    enforce_host_rate_limit(RateHost::SauceNao, preset, cancel)?;
    let boundary = "----DoujinVaultSauceNaoBoundary9f2c7a";
    let body = build_saucenao_multipart(boundary, &clean_key, &jpeg_bytes);
    let content_type = format!("multipart/form-data; boundary={boundary}");

    let mut resp = agent
        .post("https://saucenao.com/search.php")
        .header("Content-Type", &content_type)
        .header("Accept", "application/json")
        .send(&body[..])
        .map_err(|e| MetadataError::Http(format!("SauceNAO 以圖搜圖失敗：{e}")))?;

    let json_text = read_bounded_body(&mut resp, MAX_JSON_BODY_BYTES, "讀取 SauceNAO 回應失敗")?;
    parse_saucenao_json(&json_text)
}

fn encode_compact_jpeg(cover_path: &Path) -> Result<Vec<u8>, MetadataError> {
    let file = std::fs::File::open(cover_path)
        .map_err(|e| MetadataError::Http(format!("無法讀取封面縮圖：{e}")))?;
    let mut raw = Vec::new();
    file.take(MAX_LOCAL_COVER_BYTES)
        .read_to_end(&mut raw)
        .map_err(|e| MetadataError::Http(format!("讀取封面縮圖失敗：{e}")))?;
    let img = image::load_from_memory(&raw)
        .map_err(|e| MetadataError::Http(format!("解碼封面縮圖失敗：{e}")))?;
    let resized = if img.width() > SAUCENAO_UPLOAD_MAX_WIDTH {
        let new_h = ((u64::from(img.height()) * u64::from(SAUCENAO_UPLOAD_MAX_WIDTH))
            / u64::from(img.width().max(1)))
        .max(1) as u32;
        img.resize(SAUCENAO_UPLOAD_MAX_WIDTH, new_h, FilterType::Triangle)
    } else {
        img
    };
    let rgb = resized.to_rgb8();
    let mut out = Cursor::new(Vec::with_capacity(24 * 1024));
    let mut enc = image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, 80);
    enc.encode_image(&rgb)
        .map_err(|e| MetadataError::Http(format!("編碼 JPEG 失敗：{e}")))?;
    Ok(out.into_inner())
}

fn build_saucenao_multipart(boundary: &str, api_key: &str, jpeg_bytes: &[u8]) -> Vec<u8> {
    let mut body = Vec::with_capacity(jpeg_bytes.len() + 512);
    for (name, val) in [
        ("output_type", "2"),
        ("numres", "8"),
        ("db", "999"),
        ("api_key", api_key),
    ] {
        body.extend_from_slice(
            format!(
                "--{boundary}\r\nContent-Disposition: form-data; name=\"{name}\"\r\n\r\n{val}\r\n"
            )
            .as_bytes(),
        );
    }
    body.extend_from_slice(
        format!(
            "--{boundary}\r\nContent-Disposition: form-data; name=\"file\"; filename=\"cover.jpg\"\r\nContent-Type: image/jpeg\r\n\r\n"
        )
        .as_bytes(),
    );
    body.extend_from_slice(jpeg_bytes);
    body.extend_from_slice(format!("\r\n--{boundary}--\r\n").as_bytes());
    body
}

#[derive(Debug, Deserialize)]
struct SauceNaoResp {
    #[serde(default)]
    results: Vec<SauceNaoResult>,
}

#[derive(Debug, Deserialize)]
struct SauceNaoResult {
    header: SauceNaoHeader,
    data: SauceNaoData,
}

#[derive(Debug, Deserialize)]
struct SauceNaoHeader {
    #[serde(default)]
    similarity: String,
}

#[derive(Debug, Deserialize)]
struct SauceNaoData {
    #[serde(default)]
    ext_urls: Vec<String>,
    #[serde(default)]
    jp_name: Option<String>,
    #[serde(default)]
    eng_name: Option<String>,
    #[serde(default)]
    source: Option<String>,
    #[serde(default)]
    creator: Option<serde_json::Value>,
}

pub(crate) fn parse_saucenao_json(json_str: &str) -> Result<SauceNaoHints, MetadataError> {
    let resp: SauceNaoResp =
        serde_json::from_str(json_str).map_err(|e| MetadataError::Parse(e.to_string()))?;
    let mut hints = SauceNaoHints::default();

    for item in resp.results {
        let sim = item.header.similarity.trim().parse::<f32>().unwrap_or(0.0);
        if sim < SAUCENAO_MIN_SIMILARITY {
            continue;
        }
        for url in &item.data.ext_urls {
            if let Ok(r) = parse_online_reference(url)
                && !hints.references.contains(&r)
            {
                hints.references.push(r);
            }
        }
        // Prefer jp_name first (contains Kanji/Hanzi) before eng_name/source
        for cand_title in [
            item.data.jp_name.as_deref(),
            item.data.eng_name.as_deref(),
            item.data.source.as_deref(),
        ]
        .into_iter()
        .flatten()
        {
            let clean = cand_title.trim();
            if clean.chars().count() >= 2
                && !hints
                    .title_hints
                    .iter()
                    .any(|t| t.eq_ignore_ascii_case(clean))
            {
                hints.title_hints.push(clean.to_string());
            }
        }
        collect_saucenao_creators(item.data.creator.as_ref(), &mut hints.artist_hints);
    }

    Ok(hints)
}

fn collect_saucenao_creators(val: Option<&serde_json::Value>, out: &mut Vec<String>) {
    let Some(v) = val else {
        return;
    };
    match v {
        serde_json::Value::String(s) => {
            let t = s.trim();
            if !t.is_empty() && !out.iter().any(|x| x.eq_ignore_ascii_case(t)) {
                out.push(t.to_string());
            }
        }
        serde_json::Value::Array(arr) => {
            for elem in arr {
                if let Some(s) = elem.as_str().map(str::trim).filter(|s| !s.is_empty())
                    && !out.iter().any(|x| x.eq_ignore_ascii_case(s))
                {
                    out.push(s.to_string());
                }
            }
        }
        _ => {}
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::{ImageBuffer, Rgb};

    fn make_synthetic_cover(w: u32, h: u32, inverted: bool) -> DynamicImage {
        let buf = ImageBuffer::from_fn(w, h, |x, y| {
            let nx = (x * 255) / w.max(1);
            let ny = (y * 255) / h.max(1);
            let wave = if (x * 5 / w.max(1) + y * 7 / h.max(1)) % 2 == 0 {
                200u8
            } else {
                45u8
            };
            let r = ((nx + u32::from(wave)) / 2) as u8;
            let g = ((ny + u32::from(wave) / 2) % 256) as u8;
            let b = ((255 - nx + ny) / 2) as u8;
            if inverted {
                Rgb([255 - r, 255 - g, 255 - b])
            } else {
                Rgb([r, g, b])
            }
        });
        DynamicImage::ImageRgb8(buf)
    }

    #[test]
    fn perceptual_fingerprint_matches_rescaled_recompressed_cover_and_rejects_different() {
        let orig = make_synthetic_cover(520, 740, false);
        let small = orig.resize_exact(250, 356, FilterType::Triangle);
        let different = make_synthetic_cover(520, 740, true);

        let fp_orig = CoverFingerprint::from_dynamic_image(&orig);
        let fp_small = CoverFingerprint::from_dynamic_image(&small);
        let fp_diff = CoverFingerprint::from_dynamic_image(&different);

        let same_score = fp_orig.compare(&fp_small);
        assert!(same_score.is_strong_match, "score={same_score:?}");
        assert!(same_score.similarity >= 90);

        let diff_score = fp_orig.compare(&fp_diff);
        assert!(!diff_score.is_strong_match, "score={diff_score:?}");
    }

    #[test]
    fn parses_saucenao_json_extracting_refs_and_kanji_title_hints() {
        let raw = r#"{
            "results": [
                {
                    "header": { "similarity": "91.42" },
                    "data": {
                        "ext_urls": ["https://nhentai.net/g/519736/"],
                        "jp_name": "[乱視と君と。 (santa)] 彼女催眠 [中国翻訳] [DL版]",
                        "eng_name": "[Ranshi to Kimi to. (santa)] Kanojo Saimin [Chinese]",
                        "creator": ["santa"]
                    }
                },
                {
                    "header": { "similarity": "48.10" },
                    "data": {
                        "ext_urls": ["https://nhentai.net/g/999999/"],
                        "jp_name": "Low Similarity Noise"
                    }
                }
            ]
        }"#;
        let hints = parse_saucenao_json(raw).unwrap();
        assert_eq!(
            hints.references,
            vec![OnlineReference::Nhentai { id: 519736 }]
        );
        assert_eq!(
            hints.title_hints[0],
            "[乱視と君と。 (santa)] 彼女催眠 [中国翻訳] [DL版]"
        );
        assert_eq!(hints.artist_hints, vec!["santa"]);
    }
}
