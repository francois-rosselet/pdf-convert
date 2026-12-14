//! `gather`: merge chunk results in page order, write outputs, announce.

use lambda_runtime::{Error, LambdaEvent};
use pdf_convert::document::assemble;
use pdf_convert::{PageResult, Route, SCHEMA_VERSION};
use serde::Deserialize;
use serde_json::{json, Value};
use tokio::task::JoinSet;

use crate::ctx::{now_ms, Ctx, Job};
use crate::events::{self, Completed};

#[derive(Deserialize)]
pub struct Part {
    part: String,
}

#[derive(Deserialize)]
pub struct Request {
    job: Job,
    parts: Vec<Part>,
}

pub async fn handler(ctx: &Ctx, event: LambdaEvent<Request>) -> Result<Value, Error> {
    let Request { job, parts } = event.payload;

    let mut set = JoinSet::new();
    for p in &parts {
        let (s3, bucket, key) = (ctx.s3.clone(), ctx.output_bucket.clone(), p.part.clone());
        set.spawn(async move {
            let obj = s3.get_object().bucket(bucket).key(key).send().await?;
            let body = obj.body.collect().await?.into_bytes();
            Ok::<Vec<PageResult>, Error>(serde_json::from_slice(&body)?)
        });
    }
    let mut pages = Vec::new();
    while let Some(res) = set.join_next().await {
        pages.extend(res??);
    }

    let doc = assemble(pages, job.page_count, &job.source, &job.job_id);
    let (md_key, json_key) = ctx.output_keys(&job.source.key);
    ctx.put_output(&md_key, doc.markdown.into_bytes(), "text/markdown; charset=utf-8", &job.job_id).await?;
    ctx.put_output(&json_key, serde_json::to_vec_pretty(&doc.json)?, "application/json", &job.job_id).await?;

    let duration_ms = now_ms().saturating_sub(job.started_at_ms);
    let completed = Completed {
        job: &job,
        route: Route::Pipeline,
        markdown_uri: ctx.s3_uri(&md_key),
        json_uri: ctx.s3_uri(&json_key),
        pages_ocr: &doc.pages_ocr,
        pages_low_confidence: &doc.pages_low_confidence,
        duration_ms,
    };
    let detail = events::completed_detail(&completed);
    events::put(ctx, events::DETAIL_COMPLETED, &detail).await?;
    events::metrics(ctx, Route::Pipeline, &job, doc.pages_ocr.len(), duration_ms, false);

    // Best effort; the bucket lifecycle rule on the work prefix is the backstop.
    for p in &parts {
        if let Err(e) = ctx.s3.delete_object().bucket(&ctx.output_bucket).key(&p.part).send().await {
            tracing::warn!(part = %p.part, error = %e, "cleanup failed");
        }
    }

    let mut out = detail;
    out["schema_version"] = json!(SCHEMA_VERSION);
    Ok(out)
}
