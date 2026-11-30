# Quickstart

`install.sh` downloads a release binary, verifies its checksum, and runs `bfm init`. While the repository is private, build from source with [rustup](https://rustup.rs/).

Build `bfm`, the CLI and graph engine:

```bash
git clone git@github.com:superaligned-to/bfm.git
cd bfm
cargo build --release --locked -p bfm-cli
export PATH="$PWD/target/release:$PATH"

bfm init
bfm doctor
bfm serve
```

The engine listens on <http://127.0.0.1:8787> with `auth_mode = "none"` on loopback. It stores everything in PostgreSQL with the pgvector extension. `bfm init` starts one locally in Docker: container `bfm-postgres` (image `pgvector/pgvector:pg18`), volume `bfm-pg`, port `127.0.0.1:54329`, password in `~/.bfm/postgres.password`. It writes the URL into `bfm.toml` as `database_url`. If the container exists, `bfm init` reuses it. Without Docker, pass `bfm init --database-url <url>` or set `database_url` yourself. To run BFM itself in Docker, see [self-hosting.md](self-hosting.md).

## Write and recall without a model

You do not need an LLM or embedding API key to use the graph engine. Embeddings are off unless `bfm.toml` sets `embedding_driver`, so `bfm serve` makes zero external model calls.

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
bfm doctor
```

Supported harnesses and MCP details are in [agents.md](agents.md). The MCP tool schemas live in `crates/bfm-engine/src/server/mcp/tools.json`.

## Run in the background

`bfm service install` keeps BFM running in the background: it starts at login and restarts after a crash, using a launchd agent on macOS or a systemd user unit on Linux. A login-time service does not start after a reboot until someone logs in; on Linux, `loginctl enable-linger` starts it at boot.

Use `bfm service status` and `bfm doctor` to check where the server runs and whether agents can reach it.

## What `bfm init` configures

`bfm init` writes `bfm.toml` with `database_url` and embeddings off. It asks nothing and makes no model calls. For semantic search, set `embedding_driver = "openai-compatible"` and `embedding_model` in `bfm.toml` (any OpenAI-compatible endpoint, such as local Ollama), then run `bfm doctor --verify` to test it. Every key is documented in [configuration.md](configuration.md).
