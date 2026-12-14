# pdf-convert service contract — v1

This is what consuming projects may rely on. Within a major version, fields
are only **added**, never renamed or removed. `schema_version` appears in
every response, event and JSON document.

## 1. Requests

Three ways in, all with the same semantics:

| Entry | How | Gets back |
|---|---|---|
| Direct invoke (sync) | `lambda:Invoke` on `ConvertFunctionArn`, `RequestResponse` | Response below |
| Direct invoke (async) | same, `InvocationType=Event` | Completion event |
| HTTPS (optional) | `POST` to `ConvertFunctionUrl`, SigV4 (`AWS_IAM`) | Response below; HTTP 200 / 202 / 400 / 500 |
| Upload | `PutObject` under `InputPrefix` (`*.pdf`) | Completion event |

```json
{
  "bucket": "my-input-bucket",
  "key": "incoming/contract-0457.pdf",
  "options": {
    "ocr": "auto",
    "pages": [1, 2, 3],
    "route": "auto",
    "return_content": false
  },
  "correlation_id": "anything-you-want-echoed-back"
}
```

| Option | Values | Default | Meaning |
|---|---|---|---|
| `ocr` | `auto` · `force` · `off` | `auto` | `auto` OCRs only pages that need it |
| `pages` | 1-indexed list | all | Page selection |
| `route` | `auto` · `inline` · `pipeline` | `auto` | Override the cost-based routing |
| `return_content` | bool | `false` | Include Markdown + JSON in the response (inline route, ≤ 4 MB) |

Unknown fields are rejected, so typos fail loudly.

## 2. Responses

Small job (completed in the call):

```json
{
  "schema_version": "1.0",
  "status": "completed",
  "job_id": "5f0c…e1",
  "route": "inline",
  "correlation_id": "…",
  "source": { "bucket": "…", "key": "…", "etag": "\"…\"" },
  "page_count": 3,
  "estimate": { "text_pages": 2, "ocr_pages": 1, "seconds": 3.5 },
  "outputs": { "markdown": "s3://out/converted/contract-0457.md", "json": "s3://out/converted/contract-0457.json" },
  "pages_ocr": [3],
  "pages_low_confidence": [],
  "duration_ms": 4210,
  "content": { "markdown": "…", "json": { } }
}
```

Large job (handed to the pipeline): same fields with `"status": "accepted"`,
`"route": "pipeline"`, plus `execution_arn` and `chunks`. `outputs` already
holds the final locations; completion is announced by event.

Duplicate request for the same object version and options: `"status":
"completed"`, `"cached": true`, nothing is recomputed.

## 3. Outputs

`s3://<OutputBucket>/<OutputPrefix><input key without .pdf>.md` and `.json`.
Both carry S3 metadata `job-id`. A newer upload of the same key overwrites them.

JSON document:

```json
{
  "schema_version": "1.0",
  "generator": { "name": "pdf-convert", "version": "1.0.0" },
  "job_id": "…",
  "source": { "bucket": "…", "key": "…", "etag": "…" },
  "page_count": 3,
  "pages": [1, 2, 3],
  "pages_ocr": [3],
  "pages_low_confidence": [],
  "content": { }
}
```

`content` rules:

- Headings → keys, nested by level.
- Section with only text → string; only one table → array of row objects; only a list → array.
- Mixed section → object with subsections plus `_text`, `_list`, `_tables`.
- Table rows are keyed by the header row (`col_N` for blank headers). A table directly continuing one with identical headers (page/chunk break) is merged.
- `Label: value` lists, multi-line `Label: value` paragraphs and empty `Label: value` headings → fields.
- Repeated keys → `Key`, `Key (2)`, …
- All values are strings.

`pages_low_confidence`: pages where local OCR was weak, so candidates for a
stronger OCR such as Textract.

## 4. Events (EventBridge)

Bus `EventBusName`, source `EventSource` (set per project).

`detail-type: "Document Converted"`

```json
{
  "schema_version": "1.0",
  "status": "completed",
  "job_id": "…",
  "route": "inline",
  "source": { "bucket": "…", "key": "…", "etag": "…" },
  "correlation_id": "…",
  "outputs": { "markdown": "s3://…", "json": "s3://…" },
  "page_count": 12,
  "pages_ocr": [4, 5],
  "pages_low_confidence": [],
  "duration_ms": 9120
}
```

`detail-type: "Document Conversion Failed"`

```json
{
  "schema_version": "1.0",
  "status": "failed",
  "job_id": "…",
  "route": "pipeline",
  "source": { },
  "correlation_id": "…",
  "error": { "type": "States.TaskFailed", "message": "…" }
}
```

Delivery is at-least-once: use `job_id` to dedupe.

## 5. Guarantees and limits

- **Idempotent:** `job_id = hash(bucket, key, ETag, ocr, pages)`. Repeats return cached results or join the running execution. A failed job is retried on the next request.
- **Consistent:** every step reads the exact object version (ETag) the router saw.
- **Sync limits:** direct invoke up to 15 min; Function URL responses ≤ 6 MB.
- **Encrypted PDFs** are not supported in v1.
- Work files under `_work/` are temporary (deleted after gather, expire after 1 day).
