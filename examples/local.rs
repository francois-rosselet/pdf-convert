//! Run the service logic locally, without AWS:
//!
//!   cargo run --release --example local -- file.pdf [--pipeline]
//!
//! Prints the routing decision, then the JSON document. With `--pipeline`
//! the document is processed chunk by chunk (as the workers would) and the
//! result is checked against a single inline pass.
//! Needs PDFIUM_LIB_PATH, ORT_DYLIB_PATH and OCR_MODEL_DIR.

use pdf_convert::document::{assemble, SourceRef};
use pdf_convert::plan::{decide, estimate, plan_chunks, selected_pages, Policy};
use pdf_convert::{Engine, EngineConfig, OcrPolicy, RoutePreference};

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let path = args.first().expect("usage: local <file.pdf> [--pipeline]");
    let pipeline = args.iter().any(|a| a == "--pipeline");

    let engine = Engine::new(EngineConfig::from_env());
    let policy = Policy::from_env();
    let pdf = std::fs::read(path)?;
    let source = SourceRef::local(path);

    let t = std::time::Instant::now();
    let det = engine.detect(&pdf)?;
    let pages = selected_pages(&det, None)?;
    let est = estimate(&det, &pages, OcrPolicy::Auto, &policy);
    let route = decide(&est, RoutePreference::Auto, &policy);
    let chunks = plan_chunks(&det, &pages, OcrPolicy::Auto, &policy);
    eprintln!(
        "{} pages ({}), est {:.1}s for {} OCR pages -> {:?}; chunks: {:?} [{:?}]",
        det.page_count, det.pdf_type, est.seconds, est.ocr_pages, route,
        chunks.iter().map(|c| format!("{}-{}", c[0], c[c.len() - 1])).collect::<Vec<_>>(), t.elapsed()
    );

    let t = std::time::Instant::now();
    let full = engine.extract(&pdf, None, OcrPolicy::Auto)?;
    let inline = assemble(full.pages, full.page_count, &source, "local");
    eprintln!("inline: {:?}", t.elapsed());

    if pipeline {
        let t = std::time::Instant::now();
        let mut parts = Vec::new();
        for c in &chunks {
            parts.extend(engine.extract(&pdf, Some(c), OcrPolicy::Auto)?.pages);
        }
        let merged = assemble(parts, det.page_count, &source, "local");
        eprintln!(
            "pipeline ({} chunks, sequential here): {:?}; content identical to inline: {}",
            chunks.len(), t.elapsed(), merged.json["content"] == inline.json["content"]
        );
    }
    println!("{}", serde_json::to_string_pretty(&inline.json)?);
    Ok(())
}
