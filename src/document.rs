//! Final output assembly: Markdown + versioned JSON document.

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::{md2json::markdown_to_json, PageResult, SCHEMA_VERSION, VERSION};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct SourceRef {
    pub bucket: String,
    pub key: String,
    #[serde(default)]
    pub etag: String,
}

impl SourceRef {
    pub fn local(path: &str) -> Self {
        Self { bucket: String::new(), key: path.to_string(), etag: String::new() }
    }
}

pub struct Document {
    pub markdown: String,
    pub json: Value,
    pub pages_ocr: Vec<u32>,
    pub pages_low_confidence: Vec<u32>,
}

/// Join pages in order and build the JSON document. Always run on the whole
/// document so headings and tables spanning chunks nest and merge correctly.
pub fn assemble(mut pages: Vec<PageResult>, page_count: u32, source: &SourceRef, job_id: &str) -> Document {
    pages.sort_by_key(|p| p.page);
    pages.dedup_by_key(|p| p.page);
    let markdown = pages
        .iter()
        .map(|p| p.markdown.trim())
        .filter(|m| !m.is_empty())
        .collect::<Vec<_>>()
        .join("\n\n");
    let pages_ocr: Vec<u32> = pages.iter().filter(|p| p.ocr).map(|p| p.page).collect();
    let pages_low_confidence: Vec<u32> = pages.iter().filter(|p| p.low_confidence).map(|p| p.page).collect();
    let json = json!({
        "schema_version": SCHEMA_VERSION,
        "generator": { "name": "pdf-convert", "version": VERSION },
        "job_id": job_id,
        "source": source,
        "page_count": page_count,
        "pages": pages.iter().map(|p| p.page).collect::<Vec<_>>(),
        "pages_ocr": pages_ocr,
        "pages_low_confidence": pages_low_confidence,
        "content": markdown_to_json(&markdown),
    });
    Document { markdown, json, pages_ocr, pages_low_confidence }
}
