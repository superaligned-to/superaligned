# bfm-worker

Standalone ingestion worker binary for BFM.

## Architecture

- **Independent package.** Lives beside `sdks/rust` outside the root Cargo workspace (`[workspace]` in `Cargo.toml`), so the engine's crate ceilings and server binary stay independent.
- **API-only engine access.** Uses the Rust SDK (`sdks/rust`) over the public HTTP API (`/v1/graphs/{graph}/...`) with a non-admin delegating token (`delegate = true`). Every write/read on behalf of a queued origin sends `BFM-On-Behalf-Of: <origin-token>` and never replays a stored grant.
- **Worker-owned PostgreSQL schema (`bfm_worker`).** Owns its own `ingest_queue`, `ingest_log`, and `signal_buffer` tables in `bfm_worker` (configurable via `--worker-schema` / `BFM_WORKER_SCHEMA`). On startup and during ticks, any rows previously queued in the engine schema (`bfm.ingest_queue`) are migrated into `bfm_worker.ingest_queue` so no queued work is lost across upgrades.
- **Spawned by `bfm serve`.** `bfm serve` locates `bfm-worker` beside the `bfm` binary, via `BFM_WORKER_BIN`, or on `PATH`, and spawns it automatically unless `--no-worker` is passed.

## Usage

```sh
bfm-worker \
  --server-url http://127.0.0.1:8787 \
  --database-url postgres://postgres:postgres@127.0.0.1:55432/bfm \
  --worker-schema bfm_worker \
  --engine-schema bfm
```

Environment variables:

- `BFM_SERVER_URL` — engine HTTP base URL (default: `http://127.0.0.1:8787`)
- `BFM_WORKER_TOKEN` — non-admin bearer token with `delegate: true` (optional when server runs in loopback `auth_mode = "none"`)
- `BFM_DATABASE_URL` — PostgreSQL DSN for the worker schema
- `BFM_WORKER_SCHEMA` — worker-owned PostgreSQL schema name (default: `bfm_worker`)
- `BFM_ENGINE_SCHEMA` — legacy engine schema to migrate pre-existing `ingest_queue` rows from (default: `bfm`)
- `BFM_LLM_BASE_URL` / `BFM_LLM_MODEL` / `BFM_LLM_API_KEY` — optional OpenAI-compatible chat completions endpoint for extraction

## Development

```sh
cargo test
cargo clippy --all-targets -- -D warnings
```
