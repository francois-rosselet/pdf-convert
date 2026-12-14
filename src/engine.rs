//! Thin, opinionated wrapper around pdf-inspector: detection and
//! extraction with selective OCR, configured once per process.

use std::path::PathBuf;

use pdf_inspector::vision::{
    process_pdf_with_ocr_mem, ModelDownloadPolicy, OcrMode, OcrOptions, OcrPdfOptions,
    RenderOptions,
};
use serde::{Deserialize, Serialize};

use crate::Error;

/// How OCR is applied.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum OcrPolicy {
    /// OCR only the pages that need it (default).
    #[default]
    Auto,
    /// OCR every selected page.
    Force,
    /// Never OCR; scanned pages come out empty.
    Off,
}

impl OcrPolicy {
    fn mode(self) -> OcrMode {
        match self {
            OcrPolicy::Auto => OcrMode::Auto,
            OcrPolicy::Force => OcrMode::Force,
            OcrPolicy::Off => OcrMode::Off,
        }
    }
    pub fn as_str(self) -> &'static str {
        match self {
            OcrPolicy::Auto => "auto",
            OcrPolicy::Force => "force",
            OcrPolicy::Off => "off",
        }
    }
}

#[derive(Debug, Clone)]
pub struct EngineConfig {
    /// Directory holding the PP-OCRv6 model files (no network at runtime).
    pub model_dir: PathBuf,
    /// Render resolution for OCR pages.
    pub dpi: f32,
    /// Drop OCR spans below this confidence.
    pub min_confidence: f32,
}

impl EngineConfig {
    /// `OCR_MODEL_DIR` (default `/opt/models`), `OCR_DPI` (200), `OCR_MIN_CONFIDENCE` (0.45).
    pub fn from_env() -> Self {
        let var = |k: &str| std::env::var(k).ok().filter(|v| !v.is_empty());
        Self {
            model_dir: var("OCR_MODEL_DIR").unwrap_or_else(|| "/opt/models".into()).into(),
            dpi: var("OCR_DPI").and_then(|v| v.parse().ok()).unwrap_or(200.0),
            min_confidence: var("OCR_MIN_CONFIDENCE").and_then(|v| v.parse().ok()).unwrap_or(0.45),
        }
    }
}

/// Cheap pre-flight analysis (tens of ms) used for routing and chunking.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Detection {
    pub page_count: u32,
    pub pdf_type: String,
    /// 1-indexed pages the detector expects to need OCR.
    pub ocr_pages: Vec<u32>,
}

/// Final content for one page.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PageResult {
    pub page: u32,
    pub markdown: String,
    pub ocr: bool,
    pub low_confidence: bool,
}

#[derive(Debug)]
pub struct Extraction {
    pub pages: Vec<PageResult>,
    pub page_count: u32,
    pub processing_ms: u64,
}

pub struct Engine {
    config: EngineConfig,
}

impl Engine {
    pub fn new(config: EngineConfig) -> Self {
        Self { config }
    }

    pub fn detect(&self, pdf: &[u8]) -> Result<Detection, Error> {
        let r = pdf_inspector::detect_pdf_mem(pdf)?;
        Ok(Detection {
            page_count: r.page_count,
            pdf_type: format!("{:?}", r.pdf_type),
            ocr_pages: r.pages_needing_ocr,
        })
    }

    /// Extract the selected 1-indexed pages (all when `None`). Blocking and
    /// CPU-bound; call from a blocking thread in async code. The OCR engine
    /// is cached per process, so repeated calls skip model loading.
    pub fn extract(&self, pdf: &[u8], pages: Option<&[u32]>, ocr: OcrPolicy) -> Result<Extraction, Error> {
        let mut options = OcrPdfOptions::new()
            .ocr(
                OcrOptions::new()
                    .mode(ocr.mode())
                    .minimum_confidence(self.config.min_confidence)
                    .model_directory(self.config.model_dir.clone())
                    .model_downloads(ModelDownloadPolicy::Offline),
            )
            .render(RenderOptions::new().dpi(self.config.dpi));
        if let Some(pages) = pages {
            if pages.is_empty() || pages.contains(&0) {
                return Err(Error::Invalid("pages must be non-empty and 1-indexed".into()));
            }
            options = options.page_numbers(pages.iter().copied());
        }
        let r = process_pdf_with_ocr_mem(pdf, options)?;
        let pages = r
            .pages
            .into_iter()
            .map(|p| PageResult {
                page: p.page_number,
                ocr: r.pages_routed_to_ocr.contains(&p.page_number),
                low_confidence: r.pages_recommending_hosted.contains(&p.page_number),
                markdown: p.markdown,
            })
            .collect();
        Ok(Extraction { pages, page_count: r.page_count, processing_ms: r.processing_time_ms })
    }
}
