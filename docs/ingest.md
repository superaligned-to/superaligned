# Ingesting into BFM and `bfm-worker`

BFM separates ingestion from the graph engine. The engine validates incoming items, persists them to the ingest queue, and returns immediately. Extraction, turn buffering, document chunking, and entity resolution run outside the engine in `bfm-worker`, which writes results back over HTTP using `POST /v1/graphs/{graph}/mutate` and the graph-scoped worker helper routes.

- When you run `bfm serve`, the CLI locates `bfm-worker` (via `BFM_WORKER_BIN`, next to the `bfm` binary, or on `PATH`) and spawns it automatically.
- When you run `bfm serve --no-worker`, no worker starts. Queue-backed routes (`POST /v1/turns`, `POST /v1/ingest`, `POST /v1/imports`, `POST /v1/ingest-queue/retry`) return `503` (`unavailable`: `worker not running`), and `POST /v1/ingest/stream` rejects lines with reason `unavailable`.
- In self-hosted or multi-process setups, run `bfm-worker` as a standalone process pointing at the engine URL and PostgreSQL database.

Harness hooks and the ACLP endpoint (`listen_port + 1`) use the same queue via `POST /v1/turns` or ACLP `input.submitted`. There is no source registry: `source` is a free-text label on each item, and access uses the same bearer token as other routes.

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

| Field        | Required | Meaning                                                                                |
| ------------ | -------- | -------------------------------------------------------------------------------------- |
| `source`     | yes      | Who sent it. Free text, up to 128 characters.                                          |
| `kind`       | yes      | `turn`, `document`, `fact`, or `event`.                                                |
| `externalId` | no       | Idempotency key within the source, up to 256 characters.                               |
| `at`         | no       | ISO 8601 time of the item. Defaults to now. More than a day in the future is rejected. |
| `session`    | turn     | The session the turn belongs to. Turns of one session are extracted together.          |
| `actor`      | no       | A label for who acted. Defaults to the token id.                                       |
| `payload`    | yes      | An object, up to 256 KiB, shaped by the kind.                                          |

| Kind       | Payload                                                            | What happens                                                                                     |
| ---------- | ------------------------------------------------------------------ | ------------------------------------------------------------------------------------------------ |
| `turn`     | `{role: "user" or "assistant", content}`                           | Joins the session's signal buffer and is extracted with the session after the idle flush window. |
| `fact`     | `{content, category, subject?, entityRef?, structuredAttributes?}` | `bfm-worker` writes it through `POST /v1/graphs/{graph}/mutate` (`write` op).                    |
| `document` | `{text, title?, slug?, maxChunks?}`                                | `bfm-worker` chunks and imports the text. `path` and `url` sources are refused; send the text.   |
| `event`    | `{text?, ...}`                                                     | Recorded in the ingest log and marked done in the queue. Never sent to extraction.               |

## Send a batch

```bash
curl -fsS 'http://127.0.0.1:8787/v1/ingest' \
  -H 'Content-Type: application/json' \
  -d '{"items":[
    {"source":"billing","kind":"fact","externalId":"inv-1",
     "payload":{"content":"The invoice export runs nightly at 02:00.","category":"fact"}},
    {"source":"ci","kind":"event","payload":{"text":"build 77 passed on main"}}
  ]}'
```

Sending a single envelope object instead of `{"items": [...]}` is treated as a batch of one. A batch holds at most `ingest_max_batch` items and `ingest_max_body_bytes` bytes.

The response reports each item by index:

```json
{
  "results": [
    { "index": 0, "status": "accepted", "id": 41 },
    { "index": 1, "status": "rejected", "reason": "kind_invalid" }
  ],
  "accepted": 1,
  "duplicate": 0,
  "rejected": 1,
  "depth": 12,
  "credit": 488
}
```

| Status | When                                                                           |
| ------ | ------------------------------------------------------------------------------ |
| 202    | Every item was accepted or is a duplicate.                                     |
| 207    | Some items were accepted or are duplicates and some were rejected.             |
| 422    | Every item was rejected. Each carries a `reason`.                              |
| 400    | The body is not JSON, or `items` is empty or not an array.                     |
| 413    | The body is over `ingest_max_body_bytes` or the batch over `ingest_max_batch`. |
| 429    | The queue holds `ingest_queue_max_depth` items. Retry after `Retry-After`.     |
| 503    | The engine was started with `--no-worker`.                                     |

Rejection reasons: `item_invalid`, `source_missing`, `source_too_long`, `kind_missing`, `kind_invalid`, `external_id_invalid`, `external_id_too_long`, `at_invalid`, `at_in_future`, `session_invalid`, `session_missing`, `payload_missing`, `payload_invalid`, `payload_too_large`, `role_invalid`, `content_missing`, `category_missing`, `text_missing`, `structured_attributes_invalid`, `document_source_unsupported`, and `never_store` (a turn that matches a never-store rule).

## Idempotency and backpressure

- **Idempotency:** The same `source` and `externalId` is accepted once; resending returns `duplicate` with the original id. A `turn` without an `externalId` is deduplicated by session, role, `at`, and text. Other kinds without an `externalId` are not deduplicated by the queue.
- **Backpressure:** `depth` is the count of waiting or claimed items and `credit` is how many more items the queue will accept, capped at `ingest_max_batch`. When full, the batch is refused with `429` and `Retry-After: 30`.

## NDJSON stream

`POST /v1/ingest/stream` accepts one envelope per line (NDJSON) over a chunked request and writes one NDJSON result line per item:

```bash
{ echo '{"source":"ci","kind":"event","payload":{"text":"step 1"}}'; sleep 1;
  echo '{"source":"ci","kind":"event","payload":{"text":"step 2"}}'; } |
  curl -fsS --no-buffer -X POST 'http://127.0.0.1:8787/v1/ingest/stream' \
    -H 'Content-Type: application/x-ndjson' -H 'Transfer-Encoding: chunked' -T -
```

```json
{"line":1,"status":"accepted","id":51}
{"line":2,"status":"rejected","reason":"json_invalid"}
{"credit":498}
{"done":true,"lines":2,"accepted":1,"duplicate":0,"rejected":1,"retry":0}
```

- Lines are queued in batches of up to `ingest_max_batch`, emitting `{"credit": n}` after each batch.
- A malformed line is rejected with its line number and the stream continues. Lines over 1 MiB fail with `line_too_long`.
- A full queue emits `{"line":n,"status":"retry","reason":"queue_full"}` and `{"credit":0,"retryAfter":30}`.
- The stream ends with `done: true` at EOF, or `done: false` on `idle_timeout` (`ingest_stream_idle_secs`) or `stream_item_limit` (`ingest_stream_max_items`).

## Running `bfm-worker` standalone

`bfm-worker` is a standalone binary that polls its own PostgreSQL schema (`bfm_worker` by default, automatically draining any legacy rows from `bfm.ingest_queue` unless `--no-legacy-migrate` is set) and calls the engine HTTP API via the Rust SDK (`bfm`).

```bash
bfm-worker \
  --database-url "$BFM_DATABASE_URL" \
  --server-url http://127.0.0.1:8787 \
  --token "$BFM_WORKER_TOKEN" \
  --provider openai \
  --llm-base-url https://api.openai.com/v1 \
  --llm-model gpt-4.1-mini \
  --llm-api-key "$BFM_LLM_API_KEY"
```

When `auth_mode = "tokens"` is active on the engine, give `bfm-worker` a non-admin service token with `delegate = true` and the required per-graph grants (`read`, `write`). The worker forwards `BFM-On-Behalf-Of` for origin-attributed writes.

| Flag                              | Environment variable     | Default                                                 | Meaning                                                                     |
| --------------------------------- | ------------------------ | ------------------------------------------------------- | --------------------------------------------------------------------------- |
| `--config <PATH>`                 | `BFM_WORKER_CONFIG`      | none                                                    | Worker JSON config file (loaded before env and CLI overrides)               |
| `--database-url <DSN>`            | `BFM_DATABASE_URL`       | required                                                | PostgreSQL connection URL                                                   |
| `--server-url <URL>`              | `BFM_SERVER_URL`         | `http://127.0.0.1:8787`                                 | BFM engine HTTP base URL                                                    |
| `--token <TOKEN>`                 | `BFM_WORKER_TOKEN`       | none                                                    | Bearer token for the engine HTTP API                                        |
| `--worker-schema <NAME>`          | `BFM_WORKER_SCHEMA`      | `bfm_worker`                                            | PostgreSQL schema owned by the worker                                       |
| `--engine-schema <NAME>`          | `BFM_ENGINE_SCHEMA`      | `bfm`                                                   | Legacy engine schema to drain `ingest_queue` from                           |
| `--no-legacy-migrate`             | —                        | off                                                     | Skip migrating rows from the legacy engine `ingest_queue` table             |
| `--graph <NAME>`                  | `BFM_DEFAULT_GRAPH`      | `default`                                               | Default target graph for items without an explicit graph                    |
| `--provider <NAME>`               | `BFM_WORKER_PROVIDER`    | `passthrough` (or `openai` if base URL + model are set) | `passthrough`, `openai`, `claude-code`, `codex`, `opencode`, `agy`, or `pi` |
| `--llm-base-url <URL>`            | `BFM_LLM_BASE_URL`       | none                                                    | OpenAI-compatible chat completions base URL                                 |
| `--llm-model <MODEL>`             | `BFM_LLM_MODEL`          | none                                                    | Model name for OpenAI or harness provider                                   |
| `--llm-api-key <KEY>`             | `BFM_LLM_API_KEY`        | none                                                    | API key for OpenAI-compatible provider                                      |
| `--harness-bin <PATH>`            | `BFM_HARNESS_BIN`        | none                                                    | Override path for a harness CLI binary                                      |
| `--graph-instructions <G>=<TEXT>` | `BFM_GRAPH_INSTRUCTIONS` | none                                                    | Per-graph extraction instructions (repeatable; JSON map in env)             |
| `--poll-ms <MS>`                  | —                        | `1000`                                                  | Queue poll interval in milliseconds                                         |
| `--idle-flush-ms <MS>`            | —                        | `30000`                                                 | Signal buffer idle flush interval in milliseconds                           |
| `--batch-size <N>`                | —                        | `32`                                                    | Maximum queue items claimed per tick                                        |
| `--once`                          | —                        | off                                                     | Run one migration + drain + flush pass and exit                             |

## From the command line and MCP

```bash
bfm ingest --file items.ndjson --source billing --kind fact
bfm ingest --file items.ndjson --stream
```

`bfm ingest` reads JSON (an array, `{"items": [...]}`, or one envelope) or NDJSON from `--file` or stdin, fills `source` and `kind` where missing, and posts batches to the running server. It exits non-zero if any item is rejected. The MCP tool `ingest` accepts the same `items`.

## Limits

| Key                       | Default   | Meaning                                            |
| ------------------------- | --------- | -------------------------------------------------- |
| `ingest_max_batch`        | `500`     | Items in one batch, and the batch size of a stream |
| `ingest_max_body_bytes`   | `8388608` | Bytes in the body of `POST /v1/ingest`             |
| `ingest_stream_idle_secs` | `60`      | Seconds without data before a stream is closed     |
| `ingest_stream_max_items` | `1000000` | Items one stream may carry                         |

`ingest_queue_max_depth` (default `10000`) is documented in [configuration.md](configuration.md). Failing items retry with backoff and park as `failed` after 8 attempts.
