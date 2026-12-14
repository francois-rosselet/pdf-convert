# pdf-convert

A reusable PDF → Markdown + JSON service for AWS. It is built on
[pdf-inspector](https://github.com/firecrawl/pdf-inspector), with native text
extraction and local OCR (PDFium + PP-OCRv6) for scanned pages.
Built once and versioned, then deployed per project.

```
             ┌──────── small job (est. ≤ 20 s) ─── run inline ────────┐
request ──▶ convert (router)                                          ├─▶ S3 .md + .json
 (invoke,    │ head → idempotency → detect → estimate                 │   + EventBridge event
  URL, S3)   └──────── large job ─▶ Step Functions: Map(worker × N) ─▶ gather ┘
```

- **One entry point.** Callers never choose a route. Small jobs finish inside
  the call with no orchestration overhead. Large jobs fan out by planned page
  chunks, with cost-balanced chunks so the slowest worker stays short.
- **Same results either way:** same outputs, same events. The inline and
  chunked paths produce identical content (checked by `examples/local.rs`).
- **Idempotent and version-pinned:** job id = object ETag + options.
- **Tunable per project from its own metrics:** CloudWatch `EstimatedMs` vs
  `DurationMs` by `Route`.

See **[CONTRACT.md](CONTRACT.md)** for the request, response, output and event formats.

## Layout

```
src/lib.rs, engine.rs, plan.rs, document.rs, job.rs, md2json.rs   core library (no AWS deps)
src/lambda/{main,ctx,router,worker,gather,events}.rs               Lambda handlers (feature "lambda")
template.yaml                                                      SAM stack, parameterized per project
Dockerfile, Makefile                                               build, publish, deploy
examples/local.rs                                                  run routing + conversion locally
```

## Release (platform team)

```bash
make test lint
make publish VERSION=1.0.0 ARCH=arm64      # ECR repo with immutable tags + scan on push
```

Versioning: the image tag (`1.0.0-arm64`) follows the crate's semver.
`schema_version` changes major only on breaking contract changes.

To let other accounts use the image, either enable ECR replication to them,
or add a repository policy that lets them pull. The Lambda guide covers the
cross-account permissions for container images.

## Deploy (each project)

```bash
# Once per input bucket: send S3 events to EventBridge.
# CAUTION: replaces existing notification config. If the bucket already has
# notifications, enable "Amazon EventBridge" in the console instead.
aws s3api put-bucket-notification-configuration --bucket my-input \
  --notification-configuration '{"EventBridgeConfiguration": {}}'

make deploy STACK=projectx-pdf INPUT_BUCKET=my-input VERSION=1.0.0 \
  PARAMS="EventSource=projectx.pdf-convert EnableFunctionUrl=true"
```

Or embed it in a project's own template as a nested stack, after
`sam package` uploads `template.yaml` to S3:

```yaml
PdfConvert:
  Type: AWS::Serverless::Application
  Properties:
    Location: https://my-artifacts.s3.amazonaws.com/pdf-convert/1.0.0/template.yaml
    Parameters:
      ImageUri: 111122223333.dkr.ecr.eu-central-2.amazonaws.com/pdf-convert:1.0.0-arm64
      InputBucketName: !Ref Documents
      EventSource: projectx.pdf-convert
```

Key parameters: `InlineMaxSeconds` (20), `SecondsPerOcrPage` (3.5),
`OcrPagesPerChunk` (8), `MaxConcurrency` (20), `MemorySize` (4096),
`OutputBucketName` (empty = create one), `EnableS3Trigger`, `EnableFunctionUrl`.

## Consume

Wait for results by subscribing to events:

```yaml
OnConverted:
  Type: AWS::Events::Rule
  Properties:
    EventPattern:
      source: [projectx.pdf-convert]
      detail-type: [Document Converted, Document Conversion Failed]
    Targets: [{ Id: next, Arn: !GetAtt MyHandler.Arn }]
```

Or call it synchronously, for example from Python:

```python
resp = boto3.client("lambda").invoke(
    FunctionName=convert_arn,
    Payload=json.dumps({"bucket": b, "key": k, "options": {"return_content": True}}),
)
result = json.load(resp["Payload"])   # status: completed | accepted
```

Or use the library directly in Rust, without AWS:

```toml
pdf-convert = { git = "https://github.com/<org>/pdf-convert", tag = "v1.0.0" }
```

## Operate

- **Metrics:** namespace `PdfConvert/<stack>`, dimension `Route`: `Documents`,
  `Pages`, `OcrPages`, `DurationMs`, `EstimatedMs`, `CacheHits`.
- **Tuning:** if inline `DurationMs` regularly exceeds `InlineMaxSeconds`,
  raise `SecondsPerOcrPage`. If pipeline jobs are short, raise `InlineMaxSeconds`.
- **Failures:** `Document Conversion Failed` events. Pipeline executions are visible
  in Step Functions (execution name = job id). Async invokes retry once.
- **Weak OCR:** `pages_low_confidence` lists pages to send to Textract, if a project needs that.

## Local development

```bash
export PDFIUM_LIB_PATH=… ORT_DYLIB_PATH=… OCR_MODEL_DIR=…    # see Dockerfile for downloads
cargo test --features lambda
cargo run --release --example local -- some.pdf --pipeline   # routing + equivalence check + JSON
```
