# Configuration

## Cheatsheet

`superaligned init` writes `~/.superaligned/config.toml` with `database_url` and `listen_port`:

```toml
database_url = "postgres://bfm:...@127.0.0.1:54329/bfm"
listen_port = 8787
```

```bash
superaligned init
superaligned config show
superaligned embeddings status
superaligned consolidate
superaligned serve
superaligned doctor
```

- `superaligned init`: interactive setup writing `~/.superaligned/config.toml` and `worker.toml` (pass `--yes` for defaults).
- `superaligned config show`: inspect effective engine and worker feature toggles.
- `superaligned embeddings status`: check optional semantic embeddings coverage.
- `superaligned consolidate`: run an idempotent memory consolidation and dormancy pass.
- `superaligned serve`: run the local server.
- `superaligned doctor`: check the local setup.

Every config file of a local install is TOML:

- Engine config: `config.toml` (default `./config.toml` or `~/.superaligned/config.toml`, with automatic fallback to existing `bfm.toml`, override with `--config <path>` on any command).
- Worker config: `~/.superaligned/worker.toml` (override with `--worker-config <path>` or `SUPERALIGNED_WORKER_CONFIG`). Manage retrieval, mid-turn injection, deduplication, and async curator settings with `superaligned config show|enable|disable|set|reset`; see [worker.md](worker.md#configuration) for every key.

The CLI also stores the selected active graph name in `~/.superaligned/graph` (set via `superaligned graph use <name>` or `superaligned graph create <name> --use`, overridden by `SUPERALIGNED_GRAPH` or `--graph <name>`). Client CLI calls also read `SUPERALIGNED_URL` and `SUPERALIGNED_TOKEN` from the environment. Settings live in `config.toml`, `worker.toml`, and the environment only.

## Diagnostics (`superaligned doctor`)

`superaligned doctor` checks `config.toml`, registered MCP harnesses (`superaligned`, `superaligned-local`, `bfm`, or `memory`), installed ACLP lifecycle hooks, the ACLP server registry (`~/.config/aclp/servers.json`) and credentials, and the `aclp-hook` binary version. It also verifies PostgreSQL binaries, cluster version, and database connectivity, background service status (`launchd` on macOS and `systemd` user units on Linux), and `superaligned-worker` health (`/healthz`), failed spool turns (`failed.jsonl`), routed graph status, and worker logs. Pass `--fix` to install missing local PostgreSQL 18 binaries. Any failure exits 1.

## Ontologies

Each named graph in Superaligned has its own isolated PostgreSQL schema and its own versioned ontology. When a graph is created via `POST /v1/graphs`, you bind its ontology to `"default"`, `"none"` (schema-free), `"metamodel"`, or another graph (`{"graph": "<name>", "revision": <n>}`). After creation, inspect or replace any graph's ontology via `superaligned graph ontology get|import` (YAML) or `GET /v1/graphs/{graph}/ontology` and `POST /v1/graphs/{graph}/ontology/import` (HTTP JSON); see [ontologies/README.md](ontologies/README.md) and [api.md](api.md#ontologies).

At startup Superaligned imports the bundled `default` ontology into the `ontology_default` graph, if it is absent, and binds the `default` graph to it. It defines:

- **10 categories:** `fact`, `decision`, `preference`, `commitment`, `relationship`, `principle`, `moment`, `skill`, `procedure`, `correction`.
- **7 entity prefixes:** `person`, `project`, `company`, `agent`, `tool`, `topic`, `resource`.
- **2 auxiliary node types:** `turn`, `alias`.
- **10 edge types:** `about`, `co_occurs`, `supports`, `contradicts`, `elaborates`, `corrects`, `relation`, `source`, `part_of`, `depends_on`. The engine manages `supersedes` internally to track replacements.

No built-in type is locked: import a replacement or extension into `ontology_default` or any other ontology graph at runtime.

## Logging

`log_level` is `error`, `warn`, or `info` (default `info`); `SUPERALIGNED_LOG_LEVEL` overrides it. Output is one JSON object per line with `ts`, `level`, `component`, and `msg`. Each HTTP request logs a `request` line with `method`, `route` (template, never raw URL), `status`, `latency_ms`, and `request_id` (taken from `x-request-id` if valid, otherwise generated and echoed back).

## Storage

Superaligned stores everything in the PostgreSQL database named by `database_url`, which is required. Plain PostgreSQL is all it needs; no extra extensions are required.

Locally, `superaligned init` provisions plain PostgreSQL 18 under `~/.superaligned/` by default (Docker-free), or pass `--docker` to run PostgreSQL in Docker (container `bfm-postgres`, volume `bfm-pg`, `127.0.0.1:54329`) and writes `database_url`. Everywhere else, pass `--database-url <url>` or set `database_url` to your server's URL.

| Key                    | Default | Meaning                                                                   |
| ---------------------- | ------- | ------------------------------------------------------------------------- |
| `pg_pool_max`          | `10`    | Largest PostgreSQL connection pool, 4 to 1000; read-only                  |
| `http_max_connections` | `64`    | Open HTTP connections `superaligned serve` accepts, 1 to 65535; read-only |

`superaligned-server` (the Docker image binary) reads environment variables instead of a config file. Secrets are `SUPERALIGNED_DATABASE_URL` and `SUPERALIGNED_ADMIN_TOKEN`. See [self-hosting.md](self-hosting.md) for the container deployment guide.

| Variable                            | Key                    | Default   |
| ----------------------------------- | ---------------------- | --------- |
| `SUPERALIGNED_LOG_LEVEL`            | `log_level`            | `info`    |
| `SUPERALIGNED_LISTEN_ADDRESS`       | `listen_address`       | `0.0.0.0` |
| `SUPERALIGNED_LISTEN_PORT`          | `listen_port`          | `8787`    |
| `SUPERALIGNED_AUTH_MODE`            | `auth_mode`            | `none`    |
| `SUPERALIGNED_PUBLIC_URL`           | `public_url`           | none      |
| `SUPERALIGNED_ALLOWED_HOSTS`        | `allowed_hosts`        | none      |
| `SUPERALIGNED_PG_POOL_MAX`          | `pg_pool_max`          | `10`      |
| `SUPERALIGNED_HTTP_MAX_CONNECTIONS` | `http_max_connections` | `64`      |
| `SUPERALIGNED_PROJECTION_MEMORY_MB` | `projection_memory_mb` | `4096`    |
| `SUPERALIGNED_EMBEDDINGS_MODE`      | `embeddings.mode`      | `off`     |
| `SUPERALIGNED_EMBEDDINGS_BASE_URL`  | `embeddings.base_url`  | none      |
| `SUPERALIGNED_EMBEDDINGS_MODEL`     | `embeddings.model`     | none      |

Only `SUPERALIGNED_LOG_LEVEL` overrides a `config.toml` file; the rest apply when `superaligned-server` builds its configuration from the environment. An empty or whitespace-only value counts as unset.

Superaligned keeps its engine catalog tables in schema `bfm` (override with `?schema=<name>` in `database_url`) and creates an isolated PostgreSQL schema per named graph.

## In-memory projection cache

Recall and graph reads serve the current revision of each graph from an in-memory per-graph projection (records, lexical index, facts, and graph topology). Each graph builds and refreshes independently.

| Key                    | Default | Meaning                                                                            |
| ---------------------- | ------- | ---------------------------------------------------------------------------------- |
| `projection_memory_mb` | `4096`  | Megabytes of projections kept in memory across all graphs, 1 to 1048576; read-only |

When total estimated projection memory exceeds the budget, the least recently used graph's projection is evicted and rebuilt on its next read. Historical `revision` reads are answered directly from PostgreSQL without building an in-memory projection.

## Optional semantic embeddings

Semantic embeddings are strictly optional and disabled by default (`enabled = false`). Superaligned never requires `pgvector` or an embedded ONNX runtime: vectors are stored as packed `f16` `BYTEA` rows in plain PostgreSQL 18 and scanned in-memory alongside BM25 via Reciprocal Rank Fusion (RRF) with a semantic cosine similarity floor. Any timeout or unreachable endpoint fails open to pure BM25.

Configure via `superaligned init --embeddings ollama|openai`, `superaligned embeddings setup`, or `[embeddings]` in `config.toml`:

```toml
[embeddings]
enabled = true
mode = "ollama"
base_url = "http://127.0.0.1:11434/v1"
model = "qwen3-embedding:0.6b"
min_cosine = 0.48
timeout_ms = 20000
```

- `mode`: `"off"`, `"ollama"`, or `"openai"`.
- `base_url`: Ollama or any OpenAI-compatible `/v1` endpoint.
- `model`: embedding model name (default local model: `qwen3-embedding:0.6b`).
- `dimensions`: optional Matryoshka dimension cap (`16` to `4096`).
- `timeout_ms`: optional interactive query budget (`20000` ms default, with bounded retries on transient failures).
- `min_cosine`: semantic similarity floor in `[0.0, 1.0]` (`0.48` default for `qwen3-embedding`, `0.38` for other models).

Set `SUPERALIGNED_EMBEDDINGS_API_KEY` (or `embeddings.api_key` in mode-600 `config.toml`) when using a remote authenticated endpoint. `superaligned-server` turns embeddings on when `SUPERALIGNED_EMBEDDINGS_MODE` is set to anything but `off`. Manage toggles and background backfill with `superaligned config enable|disable embeddings` and `superaligned embeddings status|setup|backfill|rebuild|clear`.

## Asynchronous learning

Asynchronous learning (1-shot explicit corrections and constraints, inferred candidate corroboration, automatic supersession and contradiction handling, background consolidation, and type-specific decay curves) is configurable and toggleable via `superaligned config` across `~/.superaligned/config.toml` and `~/.superaligned/worker.toml`:

```toml
[learning]
enabled = true
type_decay = true
candidate_filtering = true
contradiction_suppression = true
corroboration_threshold = 2
dormancy_days_ephemeral = 14.0
```

Toggle the full subsystem with `superaligned config disable learning --restart` / `superaligned config enable learning --restart` (or set `SUPERALIGNED_LEARNING_ENABLED=false`), or toggle individual pieces (`learning-corrections`, `learning-corroboration`, `learning-consolidation`, `learning-decay`). Run consolidation on demand with `superaligned consolidate [--dry-run]`.

## Authentication

| Key         | Default | Meaning                                                                               |
| ----------- | ------- | ------------------------------------------------------------------------------------- |
| `auth_mode` | `none`  | `none` or `tokens`; read-only                                                         |
| `users`     | none    | Accounts in `tokens` mode, one `[[users]]` table each; read-only                      |
| `tokens`    | none    | Bearer tokens in `tokens` mode, one `[[tokens]]` table each; stored as SHA-256 hashes |

`auth_mode = "none"` admits every caller as the local administrator and is allowed only on loopback `listen_address`.

`auth_mode = "tokens"` requires `Authorization: Bearer <token>` on every `/v1` and `/mcp` request (`/healthz` and `/readyz` stay unauthenticated), and allows non-loopback binds.

Tokens carry:

- `catalog`: optional list of catalog-wide scopes (`"admin"`, `"graph-create"`).
- `grants`: per-graph scope map (`"*"` for all graphs, or specific graph names) with scopes from `["read", "write", "lifecycle", "ontology-admin", "erase"]`.
- `delegate`: optional boolean (`true` allows service tokens to pass `BFM-On-Behalf-Of`).

```toml
auth_mode = "tokens"

[[users]]
id = "ada"
name = "Ada Lovelace"
kind = "user"
email = "ada@example.com"
disabled = false

[[tokens]]
id = "ada-laptop"
user = "ada"
hash = "<64 hex characters>"
catalog = ["admin", "graph-create"]
grants = { "*" = ["read", "write", "lifecycle", "ontology-admin", "erase"] }
revoked = false

[[users]]
id = "extractor"
name = "Extraction Service"
kind = "service"

[[tokens]]
id = "extractor-1"
user = "extractor"
hash = "<64 hex characters>"
grants = { default = ["read", "write"] }
delegate = true
```

In `[[users]]`, `id` uses 1 to 64 lowercase letters, digits, `_`, or `-` (never `local`), `kind` is `"user"` or `"service"`, and `email` and `disabled` are optional. In `[[tokens]]`, `hash` is the 64-character hex SHA-256 of the bearer token.

Generate a token and hash with `token="$(openssl rand -hex 32)"` and `printf %s "$token" | shasum -a 256`. At least one active token of an enabled user must hold `catalog = ["admin"]`.
