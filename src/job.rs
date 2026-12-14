//! Request options and deterministic job identity.

use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};

use crate::OcrPolicy;

/// Which execution route the caller wants.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum RoutePreference {
    /// Let the cost estimate decide (default).
    #[default]
    Auto,
    Inline,
    Pipeline,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "lowercase")]
pub enum Route {
    Inline,
    Pipeline,
}

/// Caller-tunable options; everything has a default.
#[derive(Debug, Clone, Default, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct ConvertOptions {
    #[serde(default)]
    pub ocr: OcrPolicy,
    /// Optional 1-indexed page selection.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub pages: Option<Vec<u32>>,
    #[serde(default)]
    pub route: RoutePreference,
    /// Include Markdown/JSON in the response when completed inline and small.
    #[serde(default)]
    pub return_content: bool,
}

/// Same object version + same options ⇒ same job id. Used as the Step
/// Functions execution name and stored on outputs, which makes duplicate
/// deliveries (S3 events are at-least-once) cheap no-ops.
pub fn job_id(bucket: &str, key: &str, etag: &str, options: &ConvertOptions) -> String {
    let mut h = Sha256::new();
    for part in [bucket, key, etag.trim_matches('"'), options.ocr.as_str()] {
        h.update(part.as_bytes());
        h.update([0u8]);
    }
    if let Some(pages) = &options.pages {
        for p in pages {
            h.update(p.to_le_bytes());
        }
    }
    h.finalize().iter().take(16).map(|b| format!("{b:02x}")).collect()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn job_id_is_stable_and_option_sensitive() {
        let o = ConvertOptions::default();
        let a = job_id("b", "k.pdf", "\"abc\"", &o);
        assert_eq!(a, job_id("b", "k.pdf", "abc", &o));
        assert_eq!(a.len(), 32);
        let forced = ConvertOptions { ocr: OcrPolicy::Force, ..Default::default() };
        assert_ne!(a, job_id("b", "k.pdf", "abc", &forced));
        // route/return_content don't change the result, so not the id
        let inline = ConvertOptions { route: RoutePreference::Inline, return_content: true, ..Default::default() };
        assert_eq!(a, job_id("b", "k.pdf", "abc", &inline));
    }

    #[test]
    fn rejects_unknown_option_fields() {
        assert!(serde_json::from_str::<ConvertOptions>(r#"{"orc":"auto"}"#).is_err());
        let o: ConvertOptions = serde_json::from_str(r#"{"ocr":"force","pages":[1,2]}"#).unwrap();
        assert_eq!(o.ocr, OcrPolicy::Force);
    }
}
