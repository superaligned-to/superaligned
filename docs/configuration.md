# Configuration

## Cheatsheet

```toml
# ~/.bfm/bfm.toml
storage_driver = "postgres-embedded"    # or "postgres" with database_url
listen_port = 8787                      # ACLP listens on listen_port + 1
embedding_driver = "openai-compatible"  # or "none" for lexical-only search
embedding_model = "text-embedding-3-small"
llm_base_url = "https://api.openai.com/v1"  # OpenAI-compatible endpoint for bfm-worker
model_fast = "gpt-5.5"                  # extraction model
default_ontology = "default"            # "default", a profile ID, or "none"
backup_driver = "none"                  # or "filesystem"
```

```bash
bfm init                        # interactive setup, writes bfm.toml
bfm serve                       # run engine + spawn bfm-worker
bfm serve --no-worker           # run engine alone, no LLM required
bfm doctor                      # check config, models (--verify), hooks (--probe-hooks)
bfm backup now                  # take a snapshot
bfm ingest-queue stats          # inspect work waiting for bfm-worker
```

Every config file of a local install is TOML: `bfm.toml` (the install, default `./bfm.toml` or `~/.bfm/bfm.toml`), `~/.bfm/harness.toml` (where agent hosts reach the daemon), and optional custom ontology profile files in `~/.bfm/profiles/`. Settings live in `bfm.toml` and the environment only; a store that still holds a legacy settings document refuses to start and prints the lines to copy into `bfm.toml`.

## Diagnostics (`bfm doctor`)

`bfm doctor` makes no inference or embedding call. It prints the configured provider (for a harness CLI, the binary it found and its version; a missing binary is an error). For every text route and the embedding route it prints `configured, not verified`. Service readiness is not proof of extraction or embedding readiness.

`bfm doctor --verify` is the opt-in check. It prints one line per route with call count, model, destination (`local` or `remote (<host>)`), billing (`none`, `API key`, or `unknown`), and `synthetic input only; nothing from your memories or files is sent`. It then runs one synthetic check per unique route (chat/JSON + tools for extraction; embedding width check for embeddings). Each route ends as `verified`, `failed (<kind>)`, or `configured, not verified`; any failure exits 1. `--verify --rate` adds a 5-call sustained-rate sample.

| Failure kind   | Meaning                                                 | Fix                                                                               |
| -------------- | ------------------------------------------------------- | --------------------------------------------------------------------------------- |
| `config`       | 404, unknown model, bad URL, or unresolvable route      | Check `llm_base_url` and the model name, or run `bfm init`.                       |
| `credentials`  | 401 or 403, not signed in, bad API key                  | Check the key or sign in again; setup does not change it.                         |
| `unavailable`  | connection refused, timeout, 5xx                        | Start or reach the service and run `bfm doctor --verify` again.                   |
| `incompatible` | answer is not the JSON task, tools refused, wrong width | Pick a model that follows JSON instructions and supports tools, or fix the width. |
| `throttled`    | 429 or a quota message                                  | Wait and run `bfm doctor --verify` again.                                         |

Errors pass through the log scrubber so keys in provider messages are masked.

`bfm doctor --probe-hooks` runs each installed harness's real ACLP hook command with a synthetic `session.started` event in a scratch ACLP config and reports whether the event reached BFM. Add `--with-prompt` to also send a synthetic prompt and verify context injection.

## Models (used by `bfm-worker`)

The graph engine itself never calls an LLM. Inference settings configure extraction and judging in `bfm-worker`. `llm_provider` selects where inference comes from:

- `openai` (default): any OpenAI-compatible endpoint configured via `llm_base_url` and `llm_api_key` (OpenAI, a gateway, or local Ollama at `http://127.0.0.1:11434/v1`).
- `claude-code`, `codex`, `opencode`, `agy`, `pi`: a local coding harness CLI you are already signed in to.

A harness provider runs the CLI headless, one process per completion, with its own tools disabled, in a fresh empty temporary directory removed afterwards. Prompts go over stdin; `BFM_LLM_API_KEY`, `BFM_EMBEDDING_API_KEY`, and `BFM_DATABASE_URL` are stripped from the child environment. `llm_command` overrides the binary path (otherwise searched on `PATH`). `model_fast`, `model_deep`, `extraction_model`, and `judge_model` pass the model flag when set. `llm_timeout_ms` caps process runtime and `llm_concurrency` caps concurrent runs. Harness CLIs do not embed; configure embeddings separately or set `embedding_driver = "none"`.

| Key                | Values     | Default      |
| ------------------ | ---------- | ------------ |
| `extraction_model` | model name | `model_fast` |
| `judge_model`      | model name | `model_fast` |

Extraction uses tool calls, so its model must support them.

## Ontologies and profiles

Each named graph in BFM has its own isolated PostgreSQL schema and its own versioned ontology. When a graph is created via `POST /v1/graphs`, you bind its ontology to `"default"`, `"none"` (schema-free), `"metamodel"`, or another graph (`{"graph": "<name>", "revision": <n>}`). After creation, inspect or replace any graph's ontology at runtime with `GET /v1/graphs/{graph}/ontology` and `POST /v1/graphs/{graph}/ontology/import` (JSON or TOML); see [api.md](api.md#ontologies).

For the initial `default` graph ontology and worker extraction vocabulary, `bfm.toml` accepts `default_ontology` and `profiles` overlays:

```toml
default_ontology = "default"
profiles = ["coding", "org"]
```

If you omit `default_ontology`, BFM uses `"default"`. If you omit `profiles`, no overlays are loaded.

| Profile   | Entity types                                | Categories              | Edges                                   |
| --------- | ------------------------------------------- | ----------------------- | --------------------------------------- |
| `coding`  | module, file, service, library, ticket      | `fix_pattern`, `gotcha` | `depends_on`, `affects`, `owned_by`     |
| `product` | goal, metric, feature, customer, competitor | `assumption`, `finding` | `measured_by`, `serves`, `requested_by` |
| `org`     | team, role, vendor                          | `policy`                | `member_of`, `holds`, `owns`            |

BFM loads the base first, then overlays in order. Later definitions with the same name win within each group (categories, entity prefixes, memory edges, and entity relations). No built-in type is locked: overlays or runtime ontology imports can override any type from `default`, or you can set `default_ontology = "none"` to skip the base entirely.

The bundled `default` ontology defines:

- **10 categories:** `fact`, `decision`, `preference`, `commitment`, `relationship`, `principle`, `moment`, `skill`, `procedure`, `correction`.
- **4 entity prefixes:** `person`, `project`, `company`, `agent`.
- **7 edge types:** `about`, `co_occurs`, `supports`, `contradicts`, `elaborates`, `corrects`, `relation`. The engine manages `supersedes` internally to track replacements.

Use profile IDs (not file paths) in `default_ontology` and `profiles`. For a custom profile ID, place a TOML file (at most 64 KB) at `~/.bfm/profiles/<id>.toml`:

```toml
id = "support"

[instructions]
extract = "Record the customer's product, the symptom, the cause and the fix."
judge = "Keep fixes with their cause."

[[entity_types]]
prefix = "customer"
desc = "A customer account"

[[categories]]
name = "known_issue"
desc = "A symptom with its cause and workaround"
base_importance = 0.7

[[edge_types]]
name = "affects"
desc = "An issue in this project affects the customer"
from = ["project"]
to = ["customer"]
weight = 0.7
```

Descriptions are limited to 300 characters, extraction instructions to 2,000, and judge instructions to 600. Changes to `default_ontology`, `profiles`, or profile files take effect on restart.

Legacy 0.1 `namespaces` and `default_namespace` keys were removed; use named graphs (`/v1/graphs/{graph}`) for isolation instead.

## Local embeddings

Local embeddings use an OpenAI-compatible endpoint such as Ollama (`http://127.0.0.1:11434/v1`). BFM never runs or downloads an embedding model in-process; pull it first (for example `ollama pull nomic-embed-text`). Set `embedding_driver = "none"` to disable server-side embedding calls (lexical search, structured queries, graph algorithms, and caller-supplied vectors via `PUT /v1/graphs/{graph}/nodes/{id}/vectors` all still work).

Changing `embedding_model` or `embedding_dimensions` creates a new vector space. Run `bfm embeddings rebuild --dry-run` to inspect counts, then `bfm restart` and `bfm embeddings rebuild`. Reclaim old vectors later with `bfm embeddings rebuild --prune-old` while the server is stopped.

## Running without a worker or a model

`bfm serve --no-worker` runs the graph engine without spawning `bfm-worker` and needs no LLM key. Pair it with `embedding_driver = "none"` to make zero external model calls.

- **Works as usual:** all graph catalog routes (`/v1/graphs`), ontology export/import, atomic mutations (`POST /v1/graphs/{graph}/mutate`), node/edge reads and erasure (`DELETE /v1/graphs/{graph}/nodes/{id}`), caller-supplied vector storage and search, lexical/hybrid search, structured `query`, `traverse`, `paths`, `pagerank`, named `projections`, derived `communities`, `GET /v1/graph`, and keyword-only `POST /v1/recalls`.
- **Returns `503` (`unavailable`, `"worker not running"`):** `POST /v1/turns`, `POST /v1/ingest`, `POST /v1/imports`, and `POST /v1/ingest-queue/retry`. The MCP tools `turn_observe`, `ingest`, and `document_import` return the same error, and `POST /v1/ingest/stream` rejects each line with reason `unavailable`.

When running `bfm serve` with the worker enabled, `bfm` locates `bfm-worker` via `BFM_WORKER_BIN`, next to the `bfm` binary, or on `PATH`, and uses `BFM_WORKER_SCHEMA` (default `bfm_worker`). Standalone worker flags and environment variables are documented in [ingest.md](ingest.md#running-bfm-worker-standalone).

## Logging

`log_level` is `error`, `warn`, or `info` (default `info`); `BFM_LOG_LEVEL` overrides it. Output is one JSON object per line with `ts`, `level`, `component`, and `msg`. Each HTTP request logs a `request` line with `method`, `route` (template, never raw URL), `status`, `latency_ms`, and `request_id` (taken from `x-request-id` if valid, otherwise generated and echoed back).

## Storage

| `storage_driver`              | Data location                                                                                |
| ----------------------------- | -------------------------------------------------------------------------------------------- |
| `postgres-embedded` (default) | Managed PostgreSQL cluster under `<data_dir>/postgres`; binaries shared in `~/.bfm/postgres` |
| `postgres`                    | External PostgreSQL database named by `database_url`                                         |

| Key                    | Default | Meaning                                                          |
| ---------------------- | ------- | ---------------------------------------------------------------- |
| `pg_pool_max`          | `10`    | Largest PostgreSQL connection pool, 4 to 1000; read-only         |
| `http_max_connections` | `64`    | Open HTTP connections `bfm serve` accepts, 1 to 65535; read-only |

`bfm-server` (the Docker image binary) runs on external PostgreSQL only (`storage_driver = "postgres"`) and reads environment variables instead of a config file. Secrets are `BFM_DATABASE_URL`, `BFM_ADMIN_TOKEN`, `BFM_LLM_API_KEY`, and `BFM_EMBEDDING_API_KEY`. See [self-hosting.md](self-hosting.md) for the container deployment guide.

| Variable                   | Key                    | Default             |
| -------------------------- | ---------------------- | ------------------- |
| `BFM_STORAGE_DRIVER`       | `storage_driver`       | none                |
| `BFM_CACHE_DRIVER`         | `cache_driver`         | none                |
| `BFM_LOG_LEVEL`            | `log_level`            | `info`              |
| `BFM_LISTEN_ADDRESS`       | `listen_address`       | `0.0.0.0`           |
| `BFM_LISTEN_PORT`          | `listen_port`          | `8787`              |
| `BFM_AUTH_MODE`            | `auth_mode`            | `none`              |
| `BFM_PUBLIC_URL`           | `public_url`           | none                |
| `BFM_LLM_BASE_URL`         | `llm_base_url`         | none                |
| `BFM_MODEL_FAST`           | `model_fast`           | none                |
| `BFM_MODEL_DEEP`           | `model_deep`           | none                |
| `BFM_EMBEDDING_DRIVER`     | `embedding_driver`     | `openai-compatible` |
| `BFM_EMBEDDING_MODEL`      | `embedding_model`      | none                |
| `BFM_EMBEDDING_BASE_URL`   | `embedding_base_url`   | none                |
| `BFM_EMBEDDING_DIMENSIONS` | `embedding_dimensions` | none                |
| `BFM_PG_POOL_MAX`          | `pg_pool_max`          | `10`                |
| `BFM_HTTP_MAX_CONNECTIONS` | `http_max_connections` | `64`                |
| `BFM_PROJECTION_MEMORY_MB` | `projection_memory_mb` | `4096`              |
| `BFM_DEFAULT_ONTOLOGY`     | `default_ontology`     | `default`           |

Only `BFM_STORAGE_DRIVER`, `BFM_CACHE_DRIVER`, and `BFM_LOG_LEVEL` override a `bfm.toml` file; the rest apply when `bfm-server` builds its configuration from the environment. An empty or whitespace-only value counts as unset.

BFM keeps its engine catalog tables in schema `bfm` (override with `?schema=<name>` in `database_url`) and creates an isolated PostgreSQL schema per named graph.

## In-memory projection cache

Recall and graph reads serve the current revision of each graph from an in-memory per-graph projection (records, lexical index, facts, and graph topology). Each graph builds and refreshes independently.

| Key                    | Default | Meaning                                                                            |
| ---------------------- | ------- | ---------------------------------------------------------------------------------- |
| `projection_memory_mb` | `4096`  | Megabytes of projections kept in memory across all graphs, 1 to 1048576; read-only |

When total estimated projection memory exceeds the budget, the least recently used graph's projection is evicted and rebuilt on its next read. Historical `revision` reads are answered directly from PostgreSQL without building an in-memory projection. (Named, versioned subgraph projections managed via `/v1/graphs/{graph}/projections` are separate API resources; see [api.md](api.md#named-projections).)

## Authentication

| Key         | Default | Meaning                                                                                                  |
| ----------- | ------- | -------------------------------------------------------------------------------------------------------- |
| `auth_mode` | `none`  | `none` or `tokens`; read-only                                                                            |
| `users`     | none    | Accounts in `tokens` mode, one `[[users]]` table each; read-only                                         |
| `tokens`    | none    | Bearer tokens in `tokens` mode, one `[[tokens]]` table each; stored as SHA-256 hashes                    |

`auth_mode = "none"` admits every caller as the local administrator and is allowed only on loopback `listen_address` and loopback metrics addresses.

`auth_mode = "tokens"` requires `Authorization: Bearer <token>` on every `/v1` and `/mcp` request (`/healthz` and `/readyz` stay unauthenticated), allows non-loopback binds, and disables the ACLP listener.

Tokens carry:
- `catalog`: optional list of catalog-wide scopes (`"admin"`, `"graph-create"`).
- `grants`: per-graph scope map (`"*"` for all graphs, or specific graph names) with scopes from `["read", "write", "lifecycle", "ontology-admin", "erase"]`.
- `delegate`: optional boolean (`true` allows service tokens such as `bfm-worker` to pass `BFM-On-Behalf-Of`).

```toml
auth_mode = "tokens"

[[users]]
id = "ada"                  # 1 to 64 lowercase letters, digits, _ or -; not local or worker
name = "Ada Lovelace"
kind = "user"               # "user" or "service"
email = "ada@example.com"   # optional
disabled = false            # optional

[[tokens]]
id = "ada-laptop"
user = "ada"
hash = "<64 hex characters>"  # SHA-256 of the token
catalog = ["admin", "graph-create"]
grants = { "*" = ["read", "write", "lifecycle", "ontology-admin", "erase"] }
revoked = false

[[users]]
id = "ingest-bot"
name = "Ingestion Worker"
kind = "service"

[[tokens]]
id = "worker-1"
user = "ingest-bot"
hash = "<64 hex characters>"
grants = { default = ["read", "write"] }
delegate = true
```

Generate a token and hash with `token="$(openssl rand -hex 32)"` and `printf %s "$token" | shasum -a 256`. At least one active token of an enabled user must hold `catalog = ["admin"]`. `GET /v1/me` returns the caller's identity.

## Ingest queue

| Key                       | Default   | Meaning                                                          |
| ------------------------- | --------- | ---------------------------------------------------------------- |
| `ingest_queue_max_depth`  | `10000`   | Items waiting or claimed before new items return `429`           |
| `ingest_max_batch`        | `500`     | Items in one `POST /v1/ingest` batch                             |
| `ingest_max_body_bytes`   | `8388608` | Bytes in the body of `POST /v1/ingest`                           |
| `ingest_stream_idle_secs` | `60`      | Seconds without data before `/v1/ingest/stream` closes           |
| `ingest_stream_max_items` | `1000000` | Items one stream may carry                                       |

`bfm ingest-queue stats`, `bfm ingest-queue --status failed`, and `bfm ingest-queue retry` inspect and recover queued work.

## Extraction

| Key                      | Default        | Meaning                                                                    |
| ------------------------ | -------------- | -------------------------------------------------------------------------- |
| `signal_words`           | built-in lists | `[signal_words]` table with `high`, `medium`, and `low` regex lists        |
| `extraction_instruction` | built-in       | Instruction passed to the extraction model                                 |
| `judge_enabled`          | `true`         | Judge extracted facts for durability before writing                        |
| `corrections_enabled`    | `true`         | Apply detected corrections to the records they name                        |
| `never_store_patterns`   | `[]`           | Regex patterns a fact must not match to be written                         |

`never_store_patterns` and `signal_words` use [Rust regex syntax](https://docs.rs/regex/latest/regex/#syntax) matched case-insensitively (Unicode `\w`/`\d`/`\s`/`\b`, no look-around or backreferences). An invalid regex stops startup with the field and index.

## Metrics

Set `BFM_METRICS_LISTEN` (for example `127.0.0.1:9464`) to serve Prometheus text format 0.0.4 at `GET /metrics` on a separate listener. Non-loopback metrics binds require `auth_mode = "tokens"` and a bearer token with `catalog = ["admin"]`.

| Family                                                                 | Type               | Labels                                         |
| ---------------------------------------------------------------------- | ------------------ | ---------------------------------------------- |
| `bfm_build_info`                                                       | gauge              | `version`                                      |
| `bfm_http_requests_total`                                              | counter            | `route` (route template, or `other`), `status` |
| `bfm_http_request_duration_seconds`                                    | histogram          | `route`                                        |
| `bfm_pg_pool_wait_seconds`                                             | histogram          |                                                |
| `bfm_pg_pool_connections_in_use`                                       | gauge              |                                                |
| `bfm_llm_request_duration_seconds`, `bfm_llm_errors_total`             | histogram, counter | `tier`                                         |
| `bfm_llm_tokens_total`                                                 | counter            | `tier`, `direction` (`input` or `output`)      |
| `bfm_embedding_cache_hits_total`, `bfm_embedding_cache_misses_total`   | counter            |                                                |
| `bfm_embedding_duration_seconds`, `bfm_embedding_errors_total`         | histogram, counter |                                                |
| `bfm_recall_duration_seconds`                                          | histogram          |                                                |
| `bfm_recall_abstained_total`, `bfm_recall_packed_tokens_total`         | counter            |                                                |
| `bfm_projection_builds_total`, `bfm_projection_build_duration_seconds` | counter, histogram | `graph`, `kind` (`delta` or `full`)            |
| `bfm_memories`                                                         | gauge              | `graph`                                        |
| `bfm_ingest_retries_total`, `bfm_ingest_failures_total`                | counter            |                                                |
| `bfm_ingest_queue_depth`, `bfm_ingest_queue_oldest_queued_age_seconds` | gauge              |                                                |

## Backups

Backups are disabled until `backup_driver = "filesystem"` is set.

| Key                              | Default                     | Meaning                                                                       |
| -------------------------------- | --------------------------- | ----------------------------------------------------------------------------- |
| `backup_driver`                  | `none`                      | `none` or `filesystem`                                                        |
| `backup_dir`                     | `backups` beside `data_dir` | Filesystem sink root; must be outside `data_dir`                              |
| `backup_time_of_day`             | `03:30`                     | Local time of the daily snapshot taken by `bfm serve`                         |
| `backup_keep_daily`              | `7`                         | Newest snapshot per local day kept, for this many days                        |
| `backup_keep_weekly`             | `4`                         | Newest snapshot per ISO week kept, older than the daily ones                  |
| `backup_pg_dump`                 | `false`                     | Also store a `pg_dump`; it holds secrets in plain text                        |
| `backup_ingest_log_archive_days` | `365`                       | Days the archived ingest log text, saved before each retention sweep, is kept |

Snapshots capture graph state and ledgers, never settings, credentials, harness homes, logs, or audit trails. Snapshots are point-in-time copies: backups taken before a node is erased (`DELETE /v1/graphs/{graph}/nodes/{id}`) or purged retain prior content until those snapshots expire or are deleted. Manage snapshots with `bfm backup now`, `list`, `verify <id>`, and `restore <id> [--into <config>]`.
