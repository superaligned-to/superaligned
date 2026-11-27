# bfm-worker

Standalone, ontology-driven ingestion worker binary for BFM.

## Architecture

- **Independent package.** Lives beside `sdks/rust` outside the root Cargo workspace (`[workspace]` in `Cargo.toml`), so the engine's crate ceilings and server binary stay independent.
- **API-only engine access.** Uses the Rust SDK (`sdks/rust`) over the public HTTP API (`/v1/graphs/{graph}/...`) with a non-admin delegating token (`delegate = true`). Every write/read on behalf of a queued origin sends `BFM-On-Behalf-Of: <origin-token>` and never replays a stored grant.
- **Dynamic ontology extraction.** Reads the destination graph's ontology via `GET /v1/graphs/{graph}/ontology`, dynamically builds the extraction JSON Schema / tool definition and system prompt, and commits nodes, edges, updates, closures, memories, and retractions via atomic `POST /v1/graphs/{graph}/mutate` batches plus `POST /v1/graphs/{graph}/aliases` and `POST /v1/graphs/{graph}/nodes/{id}/recurrence`.
- **Pluggable source connectors.** Implements a `SourceConnector` trait and `ConnectorRegistry` in `src/connectors/`, shipping with `AgentSessionConnector` (`turn`, `session`, `buffer`) and `DocumentImportConnector` (`document`, `doc`, `import`).
- **Worker-owned inference & per-graph config.** Inference providers (OpenAI-compatible endpoints or headless local harness CLIs `claude-code`, `codex`, `opencode`, `agy`, `pi`) and per-graph ingestion instructions live in worker config (`--config`, CLI flags, or environment variables), never engine config.
- **Worker-owned PostgreSQL schema (`bfm_worker`).** Owns its own `ingest_queue`, `ingest_log`, and `signal_buffer` tables in `bfm_worker` (configurable via `--worker-schema` / `BFM_WORKER_SCHEMA`). On startup and during ticks, any rows previously queued in the engine schema (`bfm.ingest_queue`) are migrated into `bfm_worker.ingest_queue` so no queued work is lost across upgrades.
- **Spawned by `bfm serve`.** `bfm serve` locates `bfm-worker` beside the `bfm` binary, via `BFM_WORKER_BIN`, or on `PATH`, and spawns it automatically unless `--no-worker` is passed.

## Usage

```sh
bfm-worker \
  --server-url http://127.0.0.1:8787 \
  --database-url postgres://postgres:postgres@127.0.0.1:55432/bfm \
  --worker-schema bfm_worker \
  --engine-schema bfm \
  --provider claude-code \
  --graph-instructions "ops=Track all P0/P1 incidents and affected services."
```

Environment variables:

- `BFM_WORKER_CONFIG` — optional JSON worker config file (provider, model, per-graph instructions)
- `BFM_SERVER_URL` — engine HTTP base URL (default: `http://127.0.0.1:8787`)
- `BFM_WORKER_TOKEN` — non-admin bearer token with `delegate: true` (optional when server runs in loopback `auth_mode = "none"`)
- `BFM_DATABASE_URL` — PostgreSQL DSN for the worker schema
- `BFM_WORKER_SCHEMA` — worker-owned PostgreSQL schema name (default: `bfm_worker`)
- `BFM_ENGINE_SCHEMA` — legacy engine schema to migrate pre-existing `ingest_queue` rows from (default: `bfm`)
- `BFM_WORKER_PROVIDER` — inference provider (`passthrough`, `openai`, `claude-code`, `codex`, `opencode`, `agy`, `pi`)
- `BFM_HARNESS_BIN` — optional override path for the harness CLI binary
- `BFM_LLM_BASE_URL` / `BFM_LLM_MODEL` / `BFM_LLM_API_KEY` — OpenAI-compatible chat completions settings (and model name for harness CLIs)
- `BFM_GRAPH_INSTRUCTIONS` — JSON object mapping graph names to per-graph ingestion instructions

## Development

```sh
cargo test
cargo clippy --all-targets -- -D warnings
```
