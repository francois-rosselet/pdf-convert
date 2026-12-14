//! Process-wide clients and configuration (built once per container).

use std::sync::Arc;

use aws_sdk_s3::primitives::ByteStream;
use lambda_runtime::Error;
use pdf_convert::document::SourceRef;
use pdf_convert::plan::{Estimate, Policy};
use pdf_convert::{ConvertOptions, Engine, EngineConfig};
use serde::{Deserialize, Serialize};

pub struct Ctx {
    pub s3: aws_sdk_s3::Client,
    pub sfn: aws_sdk_sfn::Client,
    pub events: aws_sdk_eventbridge::Client,
    pub engine: Arc<Engine>,
    pub policy: Policy,
    pub output_bucket: String,
    pub output_prefix: String,
    pub work_prefix: String,
    pub state_machine_arn: Option<String>,
    pub max_concurrency: u32,
    pub event_bus: String,
    pub event_source: String,
    pub metrics_namespace: String,
}

fn env(k: &str) -> Option<String> {
    std::env::var(k).ok().filter(|v| !v.is_empty())
}

impl Ctx {
    pub async fn from_env() -> Result<Self, Error> {
        let config = aws_config::load_from_env().await;
        Ok(Self {
            s3: aws_sdk_s3::Client::new(&config),
            sfn: aws_sdk_sfn::Client::new(&config),
            events: aws_sdk_eventbridge::Client::new(&config),
            engine: Arc::new(Engine::new(EngineConfig::from_env())),
            policy: Policy::from_env(),
            output_bucket: env("OUTPUT_BUCKET").ok_or("OUTPUT_BUCKET is required")?,
            output_prefix: env("OUTPUT_PREFIX").unwrap_or_else(|| "converted/".into()),
            work_prefix: env("WORK_PREFIX").unwrap_or_else(|| "_work/".into()),
            state_machine_arn: env("STATE_MACHINE_ARN"),
            max_concurrency: env("MAX_CONCURRENCY").and_then(|v| v.parse().ok()).unwrap_or(20),
            event_bus: env("EVENT_BUS_NAME").unwrap_or_else(|| "default".into()),
            event_source: env("EVENT_SOURCE").unwrap_or_else(|| "pdf-convert".into()),
            metrics_namespace: env("METRICS_NAMESPACE").unwrap_or_else(|| "PdfConvert".into()),
        })
    }

    /// Deterministic output locations: `<prefix><key without .pdf>.{md,json}`.
    pub fn output_keys(&self, source_key: &str) -> (String, String) {
        let stem = source_key
            .strip_suffix(".pdf")
            .or_else(|| source_key.strip_suffix(".PDF"))
            .unwrap_or(source_key);
        let base = format!("{}{}", self.output_prefix, stem);
        (format!("{base}.md"), format!("{base}.json"))
    }

    pub fn s3_uri(&self, key: &str) -> String {
        format!("s3://{}/{}", self.output_bucket, key)
    }

    /// Read an object, pinned to the expected version when an ETag is known.
    pub async fn get(&self, bucket: &str, key: &str, etag: Option<&str>) -> Result<bytes::Bytes, Error> {
        let mut req = self.s3.get_object().bucket(bucket).key(key);
        if let Some(etag) = etag.filter(|e| !e.is_empty()) {
            req = req.if_match(etag);
        }
        Ok(req.send().await?.body.collect().await?.into_bytes())
    }

    pub async fn put_output(&self, key: &str, body: Vec<u8>, content_type: &str, job_id: &str) -> Result<(), Error> {
        self.s3
            .put_object()
            .bucket(&self.output_bucket)
            .key(key)
            .content_type(content_type)
            .metadata("job-id", job_id)
            .body(ByteStream::from(body))
            .send()
            .await?;
        Ok(())
    }

    /// Job id stored on an existing output, if any.
    pub async fn output_job_id(&self, key: &str) -> Result<Option<String>, Error> {
        match self.s3.head_object().bucket(&self.output_bucket).key(key).send().await {
            Ok(h) => Ok(h.metadata().and_then(|m| m.get("job-id").cloned())),
            Err(e) if e.as_service_error().is_some_and(|s| s.is_not_found()) => Ok(None),
            Err(e) => Err(e.into()),
        }
    }
}

/// Everything downstream steps need about a job; travels through Step Functions.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct Job {
    pub job_id: String,
    pub source: SourceRef,
    pub options: ConvertOptions,
    /// Always serialized (null when absent): the state machine reads it.
    #[serde(default)]
    pub correlation_id: Option<String>,
    pub page_count: u32,
    pub estimate: Estimate,
    pub started_at_ms: u64,
}

pub fn now_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}
