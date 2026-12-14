//! # pdf-convert
//!
//! Reusable PDF → Markdown + JSON conversion built on
//! [pdf-inspector](https://github.com/firecrawl/pdf-inspector):
//! native text extraction, selective local OCR for scanned pages, and a
//! heading-structured JSON view of the document.
//!
//! The library has no AWS dependencies. The `lambda` feature adds the
//! router / worker / gather handlers used by the AWS service.
//!
//! ```no_run
//! use pdf_convert::{Engine, EngineConfig, OcrPolicy, document::{assemble, SourceRef}};
//!
//! let engine = Engine::new(EngineConfig::from_env());
//! let bytes = std::fs::read("doc.pdf")?;
//! let pages = engine.extract(&bytes, None, OcrPolicy::Auto)?;
//! let doc = assemble(pages.pages, pages.page_count, &SourceRef::local("doc.pdf"), "local");
//! println!("{}", serde_json::to_string_pretty(&doc.json)?);
//! # Ok::<(), Box<dyn std::error::Error>>(())
//! ```

pub mod document;
pub mod engine;
pub mod job;
pub mod md2json;
pub mod plan;

pub use engine::{Detection, Engine, EngineConfig, Extraction, OcrPolicy, PageResult};
pub use job::{job_id, ConvertOptions, Route, RoutePreference};

/// Version of the output JSON document and event payloads.
/// Bump the major version on breaking changes.
pub const SCHEMA_VERSION: &str = "1.0";

/// Crate version, recorded in every output for traceability.
pub const VERSION: &str = env!("CARGO_PKG_VERSION");

#[derive(Debug, thiserror::Error)]
pub enum Error {
    #[error("pdf: {0}")]
    Pdf(#[from] pdf_inspector::PdfError),
    #[error("ocr pipeline: {0}")]
    Ocr(#[from] pdf_inspector::vision::OcrPipelineError),
    #[error("invalid request: {0}")]
    Invalid(String),
}
