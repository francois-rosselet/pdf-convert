//! `worker`: extract one chunk of pages and park the result in S3
//! (Step Functions state payloads are capped at 256 KB).

use lambda_runtime::{Error, LambdaEvent};
use serde::{Deserialize, Serialize};

use crate::ctx::{Ctx, Job};

#[derive(Deserialize)]
pub struct Request {
    job: Job,
    pages: Vec<u32>,
}

#[derive(Serialize)]
pub struct Response {
    part: String,
    pages: usize,
    ocr_pages: usize,
    ms: u64,
}

pub async fn handler(ctx: &Ctx, event: LambdaEvent<Request>) -> Result<Response, Error> {
    let Request { job, pages } = event.payload;
    let first = *pages.first().ok_or("empty chunk")?;

    // Pinned to the ETag the router saw: every worker reads the same version.
    let pdf = ctx.get(&job.source.bucket, &job.source.key, Some(&job.source.etag)).await?;
    let engine = ctx.engine.clone();
    let ocr = job.options.ocr;
    let selection = pages.clone();
    let r = tokio::task::spawn_blocking(move || engine.extract(&pdf, Some(&selection), ocr)).await??;

    let ocr_pages = r.pages.iter().filter(|p| p.ocr).count();
    let part = format!("{}{}/{:06}.json", ctx.work_prefix, job.job_id, first);
    ctx.put_output(&part, serde_json::to_vec(&r.pages)?, "application/json", &job.job_id).await?;

    tracing::info!(job_id = %job.job_id, first, pages = pages.len(), ocr_pages, ms = r.processing_ms, "chunk done");
    Ok(Response { part, pages: pages.len(), ocr_pages, ms: r.processing_ms })
}
