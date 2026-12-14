//! Completion / failure events and CloudWatch metrics (Embedded Metric Format).

use lambda_runtime::Error;
use serde_json::{json, Value};

use crate::ctx::{now_ms, Ctx, Job};
use pdf_convert::{Route, SCHEMA_VERSION};

pub const DETAIL_COMPLETED: &str = "Document Converted";
pub const DETAIL_FAILED: &str = "Document Conversion Failed";

pub struct Completed<'a> {
    pub job: &'a Job,
    pub route: Route,
    pub markdown_uri: String,
    pub json_uri: String,
    pub pages_ocr: &'a [u32],
    pub pages_low_confidence: &'a [u32],
    pub duration_ms: u64,
}

pub fn completed_detail(c: &Completed) -> Value {
    json!({
        "schema_version": SCHEMA_VERSION,
        "status": "completed",
        "job_id": c.job.job_id,
        "route": c.route,
        "source": c.job.source,
        "correlation_id": c.job.correlation_id,
        "outputs": { "markdown": c.markdown_uri, "json": c.json_uri },
        "page_count": c.job.page_count,
        "pages_ocr": c.pages_ocr,
        "pages_low_confidence": c.pages_low_confidence,
        "duration_ms": c.duration_ms,
    })
}

pub fn failed_detail(job: &Job, route: Option<Route>, error: &str) -> Value {
    json!({
        "schema_version": SCHEMA_VERSION,
        "status": "failed",
        "job_id": job.job_id,
        "route": route,
        "source": job.source,
        "correlation_id": job.correlation_id,
        "error": { "type": "ConversionError", "message": error },
    })
}

pub async fn put(ctx: &Ctx, detail_type: &str, detail: &Value) -> Result<(), Error> {
    let entry = aws_sdk_eventbridge::types::PutEventsRequestEntry::builder()
        .event_bus_name(&ctx.event_bus)
        .source(&ctx.event_source)
        .detail_type(detail_type)
        .detail(detail.to_string())
        .build();
    let out = ctx.events.put_events().entries(entry).send().await?;
    if out.failed_entry_count() > 0 {
        let why = out.entries().first().and_then(|e| e.error_message()).unwrap_or("unknown");
        return Err(format!("PutEvents failed: {why}").into());
    }
    Ok(())
}

/// One EMF line per finished document → metrics by Route, no API calls.
pub fn metrics(ctx: &Ctx, route: Route, job: &Job, ocr_pages: usize, duration_ms: u64, cached: bool) {
    let route = match route {
        Route::Inline => "inline",
        Route::Pipeline => "pipeline",
    };
    let line = json!({
        "_aws": {
            "Timestamp": now_ms(),
            "CloudWatchMetrics": [{
                "Namespace": ctx.metrics_namespace,
                "Dimensions": [["Route"]],
                "Metrics": [
                    {"Name": "Documents", "Unit": "Count"},
                    {"Name": "Pages", "Unit": "Count"},
                    {"Name": "OcrPages", "Unit": "Count"},
                    {"Name": "DurationMs", "Unit": "Milliseconds"},
                    {"Name": "EstimatedMs", "Unit": "Milliseconds"},
                    {"Name": "CacheHits", "Unit": "Count"}
                ]
            }]
        },
        "Route": route,
        "Documents": 1,
        "Pages": job.page_count,
        "OcrPages": ocr_pages,
        "DurationMs": duration_ms,
        "EstimatedMs": (job.estimate.seconds * 1000.0) as u64,
        "CacheHits": cached as u8,
        "job_id": job.job_id,
        "source_key": job.source.key,
    });
    println!("{line}");
}
