//! Cost estimate, route decision and chunk planning.
//!
//! Defaults come from measurements (2 vCPU ≈ 4 GB Lambda, 200 DPI):
//! ~1.4 ms per text page, 1–4 s per scanned page (dense A4 ≈ 3.5 s).
//! Every value is overridable, so each project can tune from its metrics.

use serde::{Deserialize, Serialize};

use crate::{Detection, Error, OcrPolicy, Route, RoutePreference};

#[derive(Debug, Clone)]
pub struct Policy {
    /// Jobs estimated at or below this run inline (no orchestration).
    pub inline_max_seconds: f64,
    pub seconds_per_ocr_page: f64,
    pub seconds_per_text_page: f64,
    /// Target OCR pages per worker; sets the per-chunk time budget.
    pub ocr_pages_per_chunk: u32,
    /// Hard cap on pages per worker.
    pub max_pages_per_chunk: u32,
}

impl Default for Policy {
    fn default() -> Self {
        Self {
            inline_max_seconds: 20.0,
            seconds_per_ocr_page: 3.5,
            seconds_per_text_page: 0.002,
            ocr_pages_per_chunk: 8,
            max_pages_per_chunk: 200,
        }
    }
}

impl Policy {
    /// `INLINE_MAX_SECONDS`, `SECONDS_PER_OCR_PAGE`, `SECONDS_PER_TEXT_PAGE`,
    /// `OCR_PAGES_PER_CHUNK`, `MAX_PAGES_PER_CHUNK`.
    pub fn from_env() -> Self {
        fn get<T: std::str::FromStr>(k: &str, d: T) -> T {
            std::env::var(k).ok().and_then(|v| v.parse().ok()).unwrap_or(d)
        }
        let d = Self::default();
        Self {
            inline_max_seconds: get("INLINE_MAX_SECONDS", d.inline_max_seconds),
            seconds_per_ocr_page: get("SECONDS_PER_OCR_PAGE", d.seconds_per_ocr_page),
            seconds_per_text_page: get("SECONDS_PER_TEXT_PAGE", d.seconds_per_text_page),
            ocr_pages_per_chunk: get("OCR_PAGES_PER_CHUNK", d.ocr_pages_per_chunk).max(1),
            max_pages_per_chunk: get("MAX_PAGES_PER_CHUNK", d.max_pages_per_chunk).max(1),
        }
    }
}

#[derive(Debug, Clone, Default, Serialize, Deserialize, PartialEq)]
pub struct Estimate {
    pub text_pages: u32,
    pub ocr_pages: u32,
    pub seconds: f64,
}

/// Resolve and validate the page selection (1-indexed, ascending, unique).
pub fn selected_pages(det: &Detection, selection: Option<&[u32]>) -> Result<Vec<u32>, Error> {
    match selection {
        None => Ok((1..=det.page_count).collect()),
        Some(sel) => {
            let mut v: Vec<u32> = sel.to_vec();
            v.sort_unstable();
            v.dedup();
            if v.is_empty() || v[0] == 0 || *v.last().unwrap() > det.page_count {
                return Err(Error::Invalid(format!(
                    "pages must be within 1..={} (got {sel:?})",
                    det.page_count
                )));
            }
            Ok(v)
        }
    }
}

fn needs_ocr(det: &Detection, ocr: OcrPolicy, page: u32) -> bool {
    match ocr {
        OcrPolicy::Force => true,
        OcrPolicy::Off => false,
        OcrPolicy::Auto => det.ocr_pages.contains(&page),
    }
}

pub fn estimate(det: &Detection, pages: &[u32], ocr: OcrPolicy, p: &Policy) -> Estimate {
    let ocr_pages = pages.iter().filter(|&&pg| needs_ocr(det, ocr, pg)).count() as u32;
    let text_pages = pages.len() as u32 - ocr_pages;
    Estimate {
        text_pages,
        ocr_pages,
        seconds: text_pages as f64 * p.seconds_per_text_page + ocr_pages as f64 * p.seconds_per_ocr_page,
    }
}

pub fn decide(est: &Estimate, pref: RoutePreference, p: &Policy) -> Route {
    match pref {
        RoutePreference::Inline => Route::Inline,
        RoutePreference::Pipeline => Route::Pipeline,
        RoutePreference::Auto if est.seconds <= p.inline_max_seconds => Route::Inline,
        RoutePreference::Auto => Route::Pipeline,
    }
}

/// Greedy, order-preserving chunks with roughly equal estimated cost:
/// a chunk closes when it reaches the OCR budget
/// (`ocr_pages_per_chunk × seconds_per_ocr_page`) or `max_pages_per_chunk`.
/// Text-heavy stretches therefore become large chunks and scanned stretches
/// small ones, which keeps the slowest worker (= wall time) short.
pub fn plan_chunks(det: &Detection, pages: &[u32], ocr: OcrPolicy, p: &Policy) -> Vec<Vec<u32>> {
    let budget = p.ocr_pages_per_chunk as f64 * p.seconds_per_ocr_page;
    let mut chunks = Vec::new();
    let mut cur: Vec<u32> = Vec::new();
    let mut cost = 0.0;
    for &pg in pages {
        let w = if needs_ocr(det, ocr, pg) { p.seconds_per_ocr_page } else { p.seconds_per_text_page };
        if !cur.is_empty() && (cost + w > budget + 1e-9 || cur.len() as u32 >= p.max_pages_per_chunk) {
            chunks.push(std::mem::take(&mut cur));
            cost = 0.0;
        }
        cur.push(pg);
        cost += w;
    }
    if !cur.is_empty() {
        chunks.push(cur);
    }
    chunks
}

#[cfg(test)]
mod tests {
    use super::*;

    fn det(pages: u32, ocr: &[u32]) -> Detection {
        Detection { page_count: pages, pdf_type: "Mixed".into(), ocr_pages: ocr.to_vec() }
    }

    #[test]
    fn small_text_doc_goes_inline() {
        let d = det(300, &[]);
        let pages = selected_pages(&d, None).unwrap();
        let e = estimate(&d, &pages, OcrPolicy::Auto, &Policy::default());
        assert_eq!(e.ocr_pages, 0);
        assert_eq!(decide(&e, RoutePreference::Auto, &Policy::default()), Route::Inline);
        // 300 text pages -> 2 chunks (200 cap)
        assert_eq!(plan_chunks(&d, &pages, OcrPolicy::Auto, &Policy::default()).len(), 2);
    }

    #[test]
    fn scans_go_to_pipeline_with_balanced_chunks() {
        let d = det(50, &(1..=50).collect::<Vec<_>>());
        let pages = selected_pages(&d, None).unwrap();
        let p = Policy::default();
        let e = estimate(&d, &pages, OcrPolicy::Auto, &p);
        assert_eq!(decide(&e, RoutePreference::Auto, &p), Route::Pipeline);
        let chunks = plan_chunks(&d, &pages, OcrPolicy::Auto, &p);
        assert_eq!(chunks.len(), 7);
        assert!(chunks.iter().all(|c| c.len() <= 8));
        assert_eq!(chunks.concat(), pages);
    }

    #[test]
    fn mixed_doc_keeps_text_runs_together() {
        // pages 1-40 text, 41-44 scanned, 45-100 text
        let d = det(100, &[41, 42, 43, 44]);
        let pages = selected_pages(&d, None).unwrap();
        let chunks = plan_chunks(&d, &pages, OcrPolicy::Auto, &Policy::default());
        assert_eq!(chunks.concat(), pages);
        assert!(chunks.len() <= 2, "{chunks:?}");
        // and the whole thing is cheap enough to run inline
        let e = estimate(&d, &pages, OcrPolicy::Auto, &Policy::default());
        assert!((e.seconds - (96.0 * 0.002 + 4.0 * 3.5)).abs() < 1e-9);
    }

    #[test]
    fn selection_is_validated() {
        let d = det(5, &[]);
        assert!(selected_pages(&d, Some(&[0])).is_err());
        assert!(selected_pages(&d, Some(&[6])).is_err());
        assert_eq!(selected_pages(&d, Some(&[3, 1, 3])).unwrap(), vec![1, 3]);
    }

    #[test]
    fn route_preference_overrides_estimate() {
        let e = Estimate { text_pages: 0, ocr_pages: 100, seconds: 350.0 };
        assert_eq!(decide(&e, RoutePreference::Inline, &Policy::default()), Route::Inline);
    }
}
