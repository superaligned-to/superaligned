# Quickstart

`install.sh` downloads a release binary, verifies its checksum, and runs `bfm init`. While the repository is private, build from source with [rustup](https://rustup.rs/).

Build both `bfm` (the CLI and graph engine) and `bfm-worker` (the ingestion worker that `bfm serve` spawns automatically):

```bash
git clone git@github.com:superaligned-to/bfm.git
cd bfm
cargo build --release --locked -p bfm-cli
cargo build --release --manifest-path workers/bfm-worker/Cargo.toml
export PATH="$PWD/target/release:$PWD/workers/bfm-worker/target/release:$PATH"

bfm init
bfm doctor
bfm start
```

The engine listens on <http://127.0.0.1:8787> with `auth_mode = "none"` on loopback, backed by an embedded PostgreSQL cluster managed by BFM under `~/.bfm/data/postgres` (binaries in `~/.bfm/postgres`, installed and upgraded in place via `bfm doctor --fix`). To run BFM in Docker against an external PostgreSQL instead, see [self-hosting.md](self-hosting.md).

## Run without a worker or a model

You do not need an LLM or embedding API key to use the graph engine. Pass `--no-worker` to start the engine without `bfm-worker`, and set `embedding_driver = "none"` in `bfm.toml` for zero external model calls:

```bash
bfm serve --no-worker
```

Write nodes and edges atomically into the `default` graph (or create a named graph with `POST /v1/graphs`) and search them immediately:

```bash
curl -fsS http://127.0.0.1:8787/v1/graphs/default/mutate \
  -H 'Content-Type: application/json' \
  -d '{
    "idempotency_key": "quickstart-1",
    "operations": [
      {"op": "write", "content": "Orbit stores everything in PostgreSQL 18.", "category": "decision", "entity_ref": "project:orbit"},
      {"op": "write", "content": "Orbit deploys go through Coolify.", "category": "fact", "entity_ref": "project:orbit"}
    ]
  }'

curl -fsS http://127.0.0.1:8787/v1/graphs/default/search/lexical \
  -H 'Content-Type: application/json' \
  -d '{"text": "Orbit Coolify"}'

curl -fsS http://127.0.0.1:8787/v1/recalls \
  -H 'Content-Type: application/json' \
  -d '{"prompt": "How do we ship Orbit?"}'
```

For named graphs, ontologies, projections, traversals, PageRank, and communities, see [api.md](api.md) and [sdks.md](sdks.md).

## Connect an agent harness

```bash
bfm install claude-code
bfm doctor --probe-hooks
```

Supported harnesses and MCP details are in [agents.md](agents.md). The MCP tool schemas live in `crates/bfm-server/src/mcp/tools.json`.

## Run in the background

`bfm service install` keeps BFM running in the background: it starts at login and restarts after a crash, using a launchd agent on macOS or a systemd user unit on Linux. A login-time service does not start after a reboot until someone logs in; to start BFM at boot, run `sudo bfm service install --boot` on macOS or `bfm service install --boot` on Linux (`loginctl enable-linger`).

Use `bfm service status`, `bfm status`, and `bfm doctor` to check where the server runs and whether agents can reach it.

## What `bfm init` configures

`bfm init` asks:

1. **Inference provider** (used by `bfm-worker` for extraction) — a coding harness CLI on `PATH` (`claude`, `codex`, `opencode`, `agy`, or `pi`), or an OpenAI-compatible endpoint with its API key and fast/deep model names.
2. **Embeddings** — the same endpoint, another OpenAI-compatible endpoint (such as local Ollama), or `none` for lexical/keyword-only search.
3. **Storage** — embedded PostgreSQL (`postgres-embedded`, zero config) or an external `database_url` (`postgres`).

`bfm init` writes `bfm.toml` and makes no model calls during setup. Run `bfm doctor --verify` afterwards to test configured model routes. Every config key is documented in [configuration.md](configuration.md).
