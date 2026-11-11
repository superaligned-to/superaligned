# Ingesting into memory

Anything that can send HTTP can feed memory. A request is checked, saved in the ingest queue and answered at once; a worker does the slow part (extraction, import, writing) later. There is no source registry: a source is a free-text label you put on each item, and access is the same bearer-token and `?namespace=` scoping as every other route.

Harness hooks and the ACLP endpoint (`listen_port + 1`) go through the same queue. They call `POST /v1/turns` or the ACLP `input.submitted` event, which wait for the extracted count; the routes below do not wait.

## The envelope

```json
{
  "source": "billing",
  "kind": "fact",
  "externalId": "inv-1",
  "at": "2026-11-11T10:00:00.000Z",
  "session": "optional-session-key",
  "actor": "optional-label",
  "payload": {}
}
```

| Field        | Required | Meaning                                                                                  |
| ------------ | -------- | ---------------------------------------------------------------------------------------- |
| `source`     | yes      | Who sent it. Free text, up to 128 characters.                                            |
| `kind`       | yes      | `turn`, `document`, `fact` or `event`.                                                   |
| `externalId` | no       | Idempotency key within the source, up to 256 characters.                                 |
| `at`         | no       | ISO 8601 time of the item. Defaults to now. More than a day in the future is rejected.   |
| `session`    | turn     | The session the turn belongs to. Turns of one session are extracted together.            |
| `actor`      | no       | A label for who acted. Defaults to the token id.                                         |
| `payload`    | yes      | An object, up to 256 KiB, shaped by the kind.                                            |

The namespace is not in the envelope. Send it as `?namespace=` like every other route; without it the default namespace is used.

| Kind       | Payload                                                          | What happens                                                                                       |
| ---------- | ---------------------------------------------------------------- | -------------------------------------------------------------------------------------------------- |
| `turn`     | `{role: "user" or "assistant", content}`                         | Joins the session's buffer and is extracted with the rest of the session after the idle window.    |
| `fact`     | `{content, category, subject?, entityRef?, structuredAttributes?}` | A worker writes it as a memory through the same screening as `POST /v1/memories`.                |
| `document` | `{text, title?, slug?, maxChunks?}`                              | A worker starts an import job. `path` and `url` sources are refused; send the text.                |
| `event`    | `{text?, ...}`                                                   | Recorded in the ingest log and kept as a done queue item. It is never extracted.                   |

## Send a batch

```bash
curl -fsS 'http://127.0.0.1:8787/v1/ingest?namespace=team' \
  -H 'Content-Type: application/json' \
  -d '{"items":[
    {"source":"billing","kind":"fact","externalId":"inv-1",
     "payload":{"content":"The invoice export runs nightly at 02:00.","category":"fact"}},
    {"source":"ci","kind":"event","payload":{"text":"build 77 passed on main"}}
  ]}'
```

A body that is one envelope instead of `{items: [...]}` is a batch of one. The batch holds at most `ingest_max_batch` items and `ingest_max_body_bytes` bytes.

The answer lists each item by its position:

```json
{
  "results": [
    {"index": 0, "status": "accepted", "id": 41},
    {"index": 1, "status": "rejected", "reason": "kind_invalid"}
  ],
  "accepted": 1, "duplicate": 0, "rejected": 1,
  "depth": 12, "credit": 488
}
```

| Status | When                                                                          |
| ------ | ----------------------------------------------------------------------------- |
| 202    | Every item was accepted or is a duplicate.                                    |
| 207    | Some items were accepted or are duplicates and some were rejected.            |
| 422    | Every item was rejected. Each carries a `reason`.                             |
| 400    | The body is not JSON, or `items` is empty or not an array.                    |
| 413    | The body is over `ingest_max_body_bytes` or the batch over `ingest_max_batch`. |
| 429    | The queue holds `ingest_queue_max_depth` items. Retry after `Retry-After`.    |

Rejection reasons: `item_invalid`, `source_missing`, `source_too_long`, `kind_missing`, `kind_invalid`, `external_id_invalid`, `external_id_too_long`, `at_invalid`, `at_in_future`, `session_invalid`, `session_missing`, `payload_missing`, `payload_invalid`, `payload_too_large`, `role_invalid`, `content_missing`, `category_missing`, `text_missing`, `structured_attributes_invalid`, `document_source_unsupported` and `never_store` (a turn that matches a never-store rule).

## Idempotency

The same namespace, source and `externalId` is accepted once. A resend answers `duplicate` with the id of the first item and changes nothing, so a sender can retry any request safely. A turn without an `externalId` is identified by its session, role, `at` and text, so a resend is a duplicate only when it repeats the same `at`; leave `at` out and every send is new. Other kinds without an `externalId` are not deduplicated by the queue.

## Backpressure

`depth` is the number of items waiting or claimed and `credit` is how many more items the queue will take, capped at `ingest_max_batch`. A sender that keeps `credit` above zero never sees a 429. When the queue is full the whole batch is refused with 429 and `Retry-After: 30`, and nothing in it is saved.

## Stream

`POST /v1/ingest/stream` takes one envelope per line (NDJSON) over a request that stays open, and answers with one NDJSON line per item as it is queued.

```bash
{ echo '{"source":"ci","kind":"event","payload":{"text":"step 1"}}'; sleep 1;
  echo '{"source":"ci","kind":"event","payload":{"text":"step 2"}}'; } |
  curl -fsS --no-buffer -X POST 'http://127.0.0.1:8787/v1/ingest/stream?namespace=team' \
    -H 'Content-Type: application/x-ndjson' -H 'Transfer-Encoding: chunked' -T -
```

```json
{"line":1,"status":"accepted","id":51}
{"line":2,"status":"rejected","reason":"json_invalid"}
{"credit":498}
{"done":true,"lines":2,"accepted":1,"duplicate":0,"rejected":1,"retry":0}
```

- Lines are queued in batches of up to `ingest_max_batch`, and after each batch the stream sends `{"credit": n}`. A sender that waits for credit before sending more never fills the queue. When the server stops reading, TCP slows the sender.
- A bad line is rejected with its line number and the stream goes on. A line over 1 MiB is rejected as `line_too_long`.
- A full queue answers `{"line":n,"status":"retry","reason":"queue_full"}` for each item of the batch and `{"credit":0,"retryAfter":30}`. Send those lines again later.
- The stream ends with a `done` line at EOF. It ends early with `"done":false` and an `error` of `idle_timeout` after `ingest_stream_idle_secs` without data, or `stream_item_limit` after `ingest_stream_max_items` items.
- A request without a bearer token needs `Content-Type: application/x-ndjson` (or `application/json`).

## From the command line and MCP

```bash
memory ingest --file items.ndjson --source billing --kind fact --namespace team
memory ingest --file items.ndjson --stream
```

`memory ingest` reads JSON (an array, an `{items: [...]}` object or one envelope) or NDJSON from `--file` or standard input, fills `source` and `kind` where an item lacks them, and posts it to the running daemon in batches. It exits non-zero when any item is rejected. The MCP tool `ingest` takes the same `items`.

## Limits

| Key                       | Default   | Meaning                                                        |
| ------------------------- | --------- | -------------------------------------------------------------- |
| `ingest_max_batch`        | `500`     | Items in one batch, and the batch size of a stream             |
| `ingest_max_body_bytes`   | `8388608` | Bytes in the body of `POST /v1/ingest`                         |
| `ingest_stream_idle_secs` | `60`      | Seconds without data before a stream is closed                 |
| `ingest_stream_max_items` | `1000000` | Items one stream may carry                                     |

The queue limits (`ingest_queue_max_depth`, `ingest_queue_workers`, `ingest_queue_max_attempts`, `ingest_queue_lease_secs`) are in the README.

A fact or document that fails is retried with a growing delay and parked as failed after `ingest_queue_max_attempts` attempts. `memory ingest-queue --status failed` lists them and `memory ingest-queue retry` puts them back. A document import that starts but fails later is reported by its import job, not by the queue item.
