//! EhTagTranslation `db.text.json` loader for Chinese tag localization.

use crate::error::MetadataError;
use crate::model::TagNamespace;
use serde::Deserialize;
use std::collections::HashMap;
use std::path::Path;

#[derive(Debug, Deserialize)]
struct EhDbRoot {
    data: Vec<EhNamespaceBlock>,
}

#[derive(Debug, Deserialize)]
struct EhNamespaceBlock {
    namespace: String,
    data: HashMap<String, EhTagEntry>,
}

#[derive(Debug, Deserialize)]
struct EhTagEntry {
    name: String,
}

const MAX_TRANSLATION_FILE_BYTES: u64 = 64 * 1024 * 1024;

/// Load EhTagTranslation `db.text.json` into a lookup map `(namespace, en_name) -> zh_name`.
pub fn load_eh_translation_file(
    path: &Path,
) -> Result<HashMap<(TagNamespace, String), String>, MetadataError> {
    let size = std::fs::metadata(path)?.len();
    if size > MAX_TRANSLATION_FILE_BYTES {
        return Err(MetadataError::Parse(format!(
            "翻譯辭典檔案過大（超過 {} MiB）",
            MAX_TRANSLATION_FILE_BYTES / (1024 * 1024)
        )));
    }
    let raw = std::fs::read_to_string(path)?;
    parse_eh_translation_json(&raw)
}

pub fn parse_eh_translation_json(
    json_str: &str,
) -> Result<HashMap<(TagNamespace, String), String>, MetadataError> {
    let root: EhDbRoot =
        serde_json::from_str(json_str).map_err(|e| MetadataError::Parse(e.to_string()))?;

    let mut dict = HashMap::new();
    for block in root.data {
        let Some(ns) = TagNamespace::from_str_loose(&block.namespace) else {
            continue;
        };
        for (en_raw, entry) in block.data {
            let en = en_raw.trim().to_ascii_lowercase();
            let zh = strip_markdown_links(&entry.name);
            if !en.is_empty() && !zh.is_empty() {
                dict.insert((ns, en), zh);
            }
        }
    }
    Ok(dict)
}

/// Strip inline markdown links/images sometimes present in EhTagTranslation names.
fn strip_markdown_links(raw: &str) -> String {
    let trimmed = raw.trim();
    if let Some(open) = trimmed.find('[')
        && let Some(close) = trimmed[open + 1..].find(']')
    {
        return trimmed[open + 1..open + 1 + close].trim().to_string();
    }
    trimmed.to_string()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_eh_tag_translation_json() {
        let sample = r#"{
            "data": [
                {
                    "namespace": "female",
                    "data": {
                        "glasses": { "name": "眼鏡", "intro": "..." },
                        "stockings": { "name": "[絲襪](https://example.com)" }
                    }
                },
                {
                    "namespace": "language",
                    "data": {
                        "chinese": { "name": "中文" }
                    }
                }
            ]
        }"#;
        let dict = parse_eh_translation_json(sample).expect("parse should succeed");
        assert_eq!(
            dict.get(&(TagNamespace::Female, "glasses".to_string()))
                .map(String::as_str),
            Some("眼鏡")
        );
        assert_eq!(
            dict.get(&(TagNamespace::Female, "stockings".to_string()))
                .map(String::as_str),
            Some("絲襪")
        );
        assert_eq!(
            dict.get(&(TagNamespace::Language, "chinese".to_string()))
                .map(String::as_str),
            Some("中文")
        );
    }
}
