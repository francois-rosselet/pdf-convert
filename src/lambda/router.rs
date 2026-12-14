//! `convert`: the single entry point.
//!
//! 1. Identify the job (bucket + key + ETag + options) and return early if
//!    the outputs for this exact job already exist.
//! 2. Detect (tens of ms) and estimate the work.
//! 3. Small jobs run inline and complete in this invocation; large jobs
//!    start the Step Functions pipeline and return `accepted`.
//!
//! Both routes write the same outputs and emit the same events.

use lambda_runtime::{Error, LambdaEvent};
use pdf_convert::document::{assemble, SourceRef};
use pdf_convert::plan::{decide, estimate, plan_chunks, selected_pages};
use pdf_convert::{job_id, ConvertOptions, Route, SCHEMA_VERSION};
use serde::Deserialize;
use serde_json::{json, Value};

use crate::ctx::{now_ms, Ctx, Job};
use crate::events::{self, Completed};

/// Size limit for content returned in the response (Lambda caps at 6 MB).
const MAX_INLINE_CONTENT: usize = 4 * 1024 * 1024;

#[derive(Debug, Deserialize)]
#[serde(deny_unknown_fields)]
struct Request {
    bucket: String,
    key: String,
    #[serde(default)]
    options: ConvertOptions,
    #[serde(default)]
    correlation_id: Option<String>,
}

/// Outcome mapped to HTTP status for Function URL callers.
enum Outcome {
    Ok(Value),
    Accepted(Value),
}

pub async fn handler(ctx: &Ctx, event: LambdaEvent<Value>) -> Result<Value, Error> {
    let payload = event.payload;
    let http = payload.get("requestContext").is_some() && payload.get("body").is_some();

    let parsed = if http { parse_http(&payload) } else { parse_event(&payload) };
    let req = match parsed {
        Ok(r) => r,
        Err(e) if http => return Ok(http_response(400, json!({ "error": e.to_string() }))),
        Err(e) => return Err(e),
    };

    match convert(ctx, req).await {
        Ok(Outcome::Ok(v)) if http => Ok(http_response(200, v)),
        Ok(Outcome::Accepted(v)) if http => Ok(http_response(202, v)),
        Ok(Outcome::Ok(v) | Outcome::Accepted(v)) => Ok(v),
        Err(e) if http => Ok(http_response(500, json!({ "error": e.to_string() }))),
        Err(e) => Err(e),
    }
}

async fn convert(ctx: &Ctx, req: Request) -> Result<Outcome, Error> {
    let started = now_ms();

    // 1. Identity + idempotency
    let head = ctx.s3.head_object().bucket(&req.bucket).key(&req.key).send().await?;
    let etag = head.e_tag().unwrap_or_default().to_string();
    let id = job_id(&req.bucket, &req.key, &etag, &req.options);
    let source = SourceRef { bucket: req.bucket.clone(), key: req.key.clone(), etag: etag.clone() };
    let (md_key, json_key) = ctx.output_keys(&req.key);

    let mut job = Job {
        job_id: id.clone(),
        source,
        options: req.options.clone(),
        correlation_id: req.correlation_id.clone(),
        page_count: 0,
        estimate: Default::default(),
        started_at_ms: started,
    };

    if ctx.output_job_id(&json_key).await?.as_deref() == Some(id.as_str()) {
        tracing::info!(job_id = %id, "outputs already exist for this job");
        let mut resp = response("completed", None, &job, ctx, &md_key, &json_key);
        resp["cached"] = json!(true);
        if req.options.return_content {
            let md = ctx.get(&ctx.output_bucket, &md_key, None).await?;
            let js = ctx.get(&ctx.output_bucket, &json_key, None).await?;
            attach_content(&mut resp, String::from_utf8_lossy(&md).into_owned(), serde_json::from_slice(&js)?);
        }
        return Ok(Outcome::Ok(resp));
    }

    // From here on, failures are reported as events.
    let result = run(ctx, &mut job, &md_key, &json_key).await;
    if let Err(e) = &result {
        let detail = events::failed_detail(&job, None, &e.to_string());
        if let Err(pe) = events::put(ctx, events::DETAIL_FAILED, &detail).await {
            tracing::error!(error = %pe, "could not publish failure event");
        }
    }
    result
}

async fn run(ctx: &Ctx, job: &mut Job, md_key: &str, json_key: &str) -> Result<Outcome, Error> {
    // 2. Detect + estimate
    let pdf = ctx.get(&job.source.bucket, &job.source.key, Some(&job.source.etag)).await?;
    let engine = ctx.engine.clone();
    let bytes = pdf.clone();
    let det = tokio::task::spawn_blocking(move || engine.detect(&bytes)).await??;
    let pages = selected_pages(&det, job.options.pages.as_deref())?;
    let est = estimate(&det, &pages, job.options.ocr, &ctx.policy);
    let route = decide(&est, job.options.route, &ctx.policy);
    job.page_count = det.page_count;
    job.estimate = est;

    tracing::info!(
        job_id = %job.job_id, key = %job.source.key, pdf_type = %det.pdf_type,
        pages = pages.len(), ocr_pages = job.estimate.ocr_pages,
        estimate_s = job.estimate.seconds, route = ?route, "routed"
    );

    match route {
        Route::Inline => {
            // 3a. Inline
            let engine = ctx.engine.clone();
            let ocr = job.options.ocr;
            let selection = job.options.pages.as_ref().map(|_| pages.clone());
            let extraction =
                tokio::task::spawn_blocking(move || engine.extract(&pdf, selection.as_deref(), ocr)).await??;
            let doc = assemble(extraction.pages, extraction.page_count, &job.source, &job.job_id);

            let json_bytes = serde_json::to_vec_pretty(&doc.json)?;
            // JSON last: its job-id marks the job as complete for idempotency
            ctx.put_output(md_key, doc.markdown.clone().into_bytes(), "text/markdown; charset=utf-8", &job.job_id).await?;
            ctx.put_output(json_key, json_bytes.clone(), "application/json", &job.job_id).await?;

            let duration_ms = now_ms() - job.started_at_ms;
            let completed = Completed {
                job,
                route,
                markdown_uri: ctx.s3_uri(md_key),
                json_uri: ctx.s3_uri(json_key),
                pages_ocr: &doc.pages_ocr,
                pages_low_confidence: &doc.pages_low_confidence,
                duration_ms,
            };
            events::put(ctx, events::DETAIL_COMPLETED, &events::completed_detail(&completed)).await?;
            events::metrics(ctx, route, job, doc.pages_ocr.len(), duration_ms, false);

            let mut resp = response("completed", Some(route), job, ctx, md_key, json_key);
            resp["pages_ocr"] = json!(doc.pages_ocr);
            resp["pages_low_confidence"] = json!(doc.pages_low_confidence);
            resp["duration_ms"] = json!(duration_ms);
            if job.options.return_content && doc.markdown.len() + json_bytes.len() <= MAX_INLINE_CONTENT {
                attach_content(&mut resp, doc.markdown, doc.json);
            }
            Ok(Outcome::Ok(resp))
        }
        Route::Pipeline => {
            // 3b. Pipeline
            let arn = ctx
                .state_machine_arn
                .as_deref()
                .ok_or("job needs the pipeline but STATE_MACHINE_ARN is not set")?;
            let chunks: Vec<Value> = plan_chunks(&det, &pages, job.options.ocr, &ctx.policy)
                .into_iter()
                .map(|c| json!({ "pages": c }))
                .collect();
            let input = json!({
                "job": job,
                "max_concurrency": ctx.max_concurrency,
                "chunks": chunks,
            });
            let execution_arn = start_execution(ctx, arn, &job.job_id, &input.to_string()).await?;

            let mut resp = response("accepted", Some(route), job, ctx, md_key, json_key);
            resp["execution_arn"] = json!(execution_arn);
            resp["chunks"] = json!(chunks.len());
            Ok(Outcome::Accepted(resp))
        }
    }
}

/// Start (or join) the execution named after the job. A running or
/// succeeded execution with that name is reused; a failed one is retried
/// under a suffixed name (Standard names are reserved for 90 days).
async fn start_execution(ctx: &Ctx, arn: &str, job_id: &str, input: &str) -> Result<String, Error> {
    match ctx.sfn.start_execution().state_machine_arn(arn).name(job_id).input(input).send().await {
        Ok(out) => Ok(out.execution_arn().to_string()),
        Err(e) if e.as_service_error().is_some_and(|s| s.is_execution_already_exists()) => {
            let existing = format!("{}:{}", arn.replacen(":stateMachine:", ":execution:", 1), job_id);
            let status = ctx.sfn.describe_execution().execution_arn(&existing).send().await?;
            use aws_sdk_sfn::types::ExecutionStatus as S;
            match status.status() {
                S::Running | S::Succeeded | S::PendingRedrive => Ok(existing),
                _ => {
                    let retry_name = format!("{job_id}-{}", now_ms());
                    let out = ctx.sfn.start_execution().state_machine_arn(arn).name(retry_name).input(input).send().await?;
                    Ok(out.execution_arn().to_string())
                }
            }
        }
        Err(e) => Err(e.into()),
    }
}

fn response(status: &str, route: Option<Route>, job: &Job, ctx: &Ctx, md_key: &str, json_key: &str) -> Value {
    json!({
        "schema_version": SCHEMA_VERSION,
        "status": status,
        "job_id": job.job_id,
        "route": route,
        "correlation_id": job.correlation_id,
        "source": job.source,
        "page_count": job.page_count,
        "estimate": job.estimate,
        "outputs": { "markdown": ctx.s3_uri(md_key), "json": ctx.s3_uri(json_key) },
    })
}

fn attach_content(resp: &mut Value, markdown: String, json: Value) {
    resp["content"] = json!({ "markdown": markdown, "json": json });
}

fn http_response(status: u16, body: Value) -> Value {
    json!({
        "statusCode": status,
        "headers": { "content-type": "application/json" },
        "body": body.to_string(),
    })
}

fn parse_http(v: &Value) -> Result<Request, Error> {
    let method = v["requestContext"]["http"]["method"].as_str().unwrap_or("POST");
    if method != "POST" {
        return Err(format!("{method} not allowed; POST a JSON request").into());
    }
    let raw = v["body"].as_str().unwrap_or_default();
    let body = if v["isBase64Encoded"].as_bool() == Some(true) {
        decode_base64(raw).ok_or("invalid base64 body")?
    } else {
        raw.as_bytes().to_vec()
    };
    Ok(serde_json::from_slice(&body)?)
}

/// Direct invoke, EventBridge "Object Created", or S3 notification.
fn parse_event(v: &Value) -> Result<Request, Error> {
    if v.get("bucket").is_some() {
        return Ok(serde_json::from_value(v.clone())?);
    }
    let d = &v["detail"];
    if let (Some(b), Some(k)) = (d["bucket"]["name"].as_str(), d["object"]["key"].as_str()) {
        return Ok(Request { bucket: b.into(), key: decode_s3_key(k), options: Default::default(), correlation_id: None });
    }
    let s3 = &v["Records"][0]["s3"];
    if let (Some(b), Some(k)) = (s3["bucket"]["name"].as_str(), s3["object"]["key"].as_str()) {
        return Ok(Request { bucket: b.into(), key: decode_s3_key(k), options: Default::default(), correlation_id: None });
    }
    Err("expected {bucket, key, options?}, an EventBridge S3 event or an S3 notification".into())
}

/// S3 event keys are URL-encoded with `+` for spaces.
pub fn decode_s3_key(key: &str) -> String {
    let b = key.as_bytes();
    let mut out = Vec::with_capacity(b.len());
    let mut i = 0;
    let hex = |c: u8| (c as char).to_digit(16).map(|d| d as u8);
    while i < b.len() {
        match b[i] {
            b'+' => out.push(b' '),
            b'%' if i + 2 < b.len() => match (hex(b[i + 1]), hex(b[i + 2])) {
                (Some(h), Some(l)) => {
                    out.push(h << 4 | l);
                    i += 2;
                }
                _ => out.push(b'%'),
            },
            c => out.push(c),
        }
        i += 1;
    }
    String::from_utf8_lossy(&out).into_owned()
}

fn decode_base64(s: &str) -> Option<Vec<u8>> {
    let val = |c: u8| -> Option<u32> {
        Some(match c {
            b'A'..=b'Z' => c - b'A',
            b'a'..=b'z' => c - b'a' + 26,
            b'0'..=b'9' => c - b'0' + 52,
            b'+' | b'-' => 62,
            b'/' | b'_' => 63,
            _ => return None,
        } as u32)
    };
    let clean: Vec<u8> = s.bytes().filter(|c| !c.is_ascii_whitespace() && *c != b'=').collect();
    let mut out = Vec::with_capacity(clean.len() * 3 / 4);
    for chunk in clean.chunks(4) {
        let mut n = 0u32;
        for (i, &c) in chunk.iter().enumerate() {
            n |= val(c)? << (18 - 6 * i);
        }
        let bytes = n.to_be_bytes();
        out.extend_from_slice(&bytes[1..chunk.len()]);
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn parses_all_input_shapes() {
        let direct = json!({"bucket":"b","key":"a.pdf","options":{"ocr":"force"},"correlation_id":"c1"});
        let r = parse_event(&direct).unwrap();
        assert_eq!((r.bucket.as_str(), r.key.as_str(), r.correlation_id.as_deref()), ("b", "a.pdf", Some("c1")));

        let eb = json!({"detail":{"bucket":{"name":"b"},"object":{"key":"in/red+flower%C3%A9.pdf"}}});
        assert_eq!(parse_event(&eb).unwrap().key, "in/red floweré.pdf");

        let s3 = json!({"Records":[{"s3":{"bucket":{"name":"b"},"object":{"key":"x+y.pdf"}}}]});
        assert_eq!(parse_event(&s3).unwrap().key, "x y.pdf");

        assert!(parse_event(&json!({"bucket":"b","key":"k","oops":1})).is_err());
    }

    #[test]
    fn parses_function_url_bodies() {
        let body = r#"{"bucket":"b","key":"k.pdf"}"#;
        let plain = json!({"requestContext":{"http":{"method":"POST"}},"body":body,"isBase64Encoded":false});
        assert_eq!(parse_http(&plain).unwrap().key, "k.pdf");
        let b64 = json!({"requestContext":{"http":{"method":"POST"}},
            "body":"eyJidWNrZXQiOiJiIiwia2V5Ijoiay5wZGYifQ==","isBase64Encoded":true});
        assert_eq!(parse_http(&b64).unwrap().bucket, "b");
        let get = json!({"requestContext":{"http":{"method":"GET"}},"body":""});
        assert!(parse_http(&get).is_err());
    }
}
