# Quickstart

`install.sh` downloads release binaries (`superaligned` and its `bfm` compatibility alias), verifies their checksum, and runs `superaligned init`. While the repository is private, build from source with [rustup](https://rustup.rs/).

Build `superaligned`, the CLI and graph engine:

```bash
git clone git@github.com:superaligned-to/superaligned.git
cd superaligned
cargo build --release --locked -p superaligned-cli
export PATH="$PWD/target/release:$PATH"

superaligned init
superaligned doctor
superaligned serve
```

The engine listens on <http://127.0.0.1:8787> with `auth_mode = "none"` on loopback. It stores everything in PostgreSQL. In a terminal, `superaligned init` runs an interactive setup wizard that lets you pick storage (local Docker-free PostgreSQL 18 under `~/.superaligned/`, Docker `postgres:18-alpine`, or an existing PostgreSQL URL), optionally installs the background service, and connects detected agent harnesses. Pass `--yes` (or set `BFM_NO_PROMPT=1`) for non-interactive local PostgreSQL 18 setup, `--docker` for Docker, or `--database-url <url>` for an external PostgreSQL 18 server. To run Superaligned itself in Docker, see [self-hosting.md](self-hosting.md).

## Write and recall without a model

You do not need an LLM or API key to use the graph engine: `superaligned serve` makes zero external model calls.

Write nodes and edges atomically into the `default` graph (or create a named graph with `POST /v1/graphs`) and search them immediately:

```bash
curl -fsS http://127.0.0.1:8787/v1/graphs/default/apply \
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

For named graphs, ontologies, and traversals, see [api.md](api.md) and [sdks.md](sdks.md).

## Connect an agent harness

```bash
superaligned connect claude-code
superaligned doctor
```

Supported harnesses and MCP details are in [agents.md](agents.md). The MCP tool schemas live in `crates/bfm-engine/src/server/mcp/tools.json`.

## Run in the background

`superaligned service install` keeps Superaligned running in the background: it starts at login and restarts after a crash, using a launchd agent on macOS or a systemd user unit on Linux. A login-time service does not start after a reboot until someone logs in; on Linux, `loginctl enable-linger` starts it at boot.

Use `superaligned service status` and `superaligned doctor` to check where the server runs and whether agents can reach it.

## What `superaligned init` configures

`superaligned init` writes `bfm.toml` with `database_url`. It asks nothing and makes no model calls. Every key is documented in [configuration.md](configuration.md).
