//! Lambda entry: one image, three handlers selected by `PDF_CONVERT_HANDLER`:
//! `convert` (router, default), `worker`, `gather`.
//! Build-time only: `pdf-convert --fetch-models <dir>`.

mod ctx;
mod events;
mod gather;
mod router;
mod worker;

use std::path::PathBuf;

use lambda_runtime::{service_fn, Error};
use pdf_inspector::vision::{HttpModelDownloader, ModelDownloadPolicy, ModelStore, PP_OCR_V6_SMALL};

fn fetch_models(dir: &str) -> Result<(), Error> {
    let staging = PathBuf::from(dir).join(".cache");
    let paths = ModelStore::new(&staging).resolve_or_download(
        &PP_OCR_V6_SMALL,
        ModelDownloadPolicy::IfMissing,
        &HttpModelDownloader::default(),
    )?;
    for (_, path) in paths.iter() {
        let name = path.file_name().ok_or("bad model path")?;
        std::fs::copy(path, PathBuf::from(dir).join(name))?;
    }
    std::fs::remove_dir_all(&staging)?;
    println!("OCR models ready in {dir} ({})", paths.revision());
    Ok(())
}

#[tokio::main]
async fn main() -> Result<(), Error> {
    let args: Vec<String> = std::env::args().collect();
    if args.get(1).map(String::as_str) == Some("--fetch-models") {
        return fetch_models(args.get(2).map(String::as_str).unwrap_or("/opt/models"));
    }

    tracing_subscriber::fmt()
        .with_env_filter(tracing_subscriber::EnvFilter::from_default_env())
        .json()
        .without_time()
        .init();

    let handler = std::env::var("PDF_CONVERT_HANDLER").unwrap_or_else(|_| "convert".into());
    let ctx = ctx::Ctx::from_env().await?;
    let ctx = &ctx;
    match handler.as_str() {
        "convert" => lambda_runtime::run(service_fn(move |e| router::handler(ctx, e))).await,
        "worker" => lambda_runtime::run(service_fn(move |e| worker::handler(ctx, e))).await,
        "gather" => lambda_runtime::run(service_fn(move |e| gather::handler(ctx, e))).await,
        other => Err(format!("unknown PDF_CONVERT_HANDLER {other:?}").into()),
    }
}
