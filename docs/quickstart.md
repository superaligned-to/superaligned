# Quickstart

On macOS and Linux, `install.sh` downloads release binaries (`superaligned`, `aclp-hook`, and `superaligned-worker`), verifies their SHA-256 checksum, installs them to `~/.local/bin`, and runs `superaligned init` (or `superaligned init --yes --connect` when output is not a terminal):

```sh
curl -fsSL https://superaligned.to/install.sh | sh
```

On Windows (PowerShell), `install.ps1` downloads `superaligned-windows-x86_64.zip` or `superaligned-windows-aarch64.zip` (falling back to the `.tar.gz` archive on older releases), verifies its SHA-256 checksum, installs `superaligned.exe`, `superaligned-worker.exe`, and `aclp-hook.exe` to `%LOCALAPPDATA%\superaligned\bin`, adds it to your user `Path`, and runs `superaligned init --yes --connect`:

```powershell
irm https://superaligned.to/install.ps1 | iex
```

For non-interactive setup on macOS and Linux (local PostgreSQL 18 without Docker, background service, and connecting every installed agent):

```sh
curl -fsSL https://superaligned.to/install.sh | SUPERALIGNED_NO_PROMPT=1 sh
export PATH="$HOME/.local/bin:$PATH"
superaligned init --yes && superaligned start && superaligned connect --all
```

Local PostgreSQL 18 cannot run as root, so as root `install.sh` stops before it installs anything unless Superaligned is already configured. Run it as a normal user, or install with `SUPERALIGNED_NO_PROMPT=1` and then run `superaligned init --cloud`, `superaligned init --docker` or `superaligned init --database-url <url>`.

Environment overrides supported by `install.sh` and `install.ps1`: `SUPERALIGNED_VERSION`, `SUPERALIGNED_INSTALL_DIR`, `SUPERALIGNED_RELEASE_BASE_URL`, and `SUPERALIGNED_NO_PROMPT` (`1` or `true`).

## Build from source

To build from a source checkout with [rustup](https://rustup.rs/):

```bash
git clone https://github.com/superaligned-to/superaligned.git
cd superaligned
cargo build --release --locked -p superaligned-cli
cargo build --release --locked --manifest-path workers/default/Cargo.toml
export PATH="$PWD/target/release:$PWD/workers/default/target/release:$PATH"

superaligned init
superaligned doctor
superaligned start --here
```

The engine listens on <http://127.0.0.1:8787> with `auth_mode = "none"` on loopback. It stores everything in PostgreSQL. In a terminal, `superaligned init` first asks where your agents keep their memory: on this computer or in [Superaligned Cloud](#personal-cloud-and-switching-modes). On this computer it asks which database to use (a built-in Docker-free PostgreSQL 18 under `~/.superaligned/`, Docker with `postgres:18-alpine`, or a PostgreSQL database you already run), optionally installs the background service, and connects detected agent harnesses. Local Docker-free PostgreSQL 18 binaries on macOS require macOS 15 or newer (both Apple Silicon and Intel); on older macOS releases, pass `--docker`, `--database-url <url>`, or `--cloud`. On Linux they need glibc 2.34 or newer, as in Ubuntu 22.04, Debian 12 or RHEL 9; on older systems, pass one of the same options. On Windows ARM64, local PostgreSQL 18 runs the pinned `x86_64` Windows binaries under Windows 11 Prism emulation. Pass `--yes` (or set `SUPERALIGNED_NO_PROMPT=1`) for non-interactive local PostgreSQL 18 setup (`--yes` is idempotent and keeps an existing config unless `--force` is passed), `--docker` for Docker, or `--database-url <url>` for an external PostgreSQL 18 server. To run Superaligned itself in Docker, see [self-hosting.md](self-hosting.md).

## Write and recall without a model

You do not need an LLM or API key to use the graph engine: `superaligned start --here` makes zero external model calls.

Write nodes and edges from the CLI without raw JSON (`remember`, `memory`, `entity`) or via atomic HTTP apply batches, and recall them immediately:

```bash
superaligned remember "Use PostgreSQL as our primary database." --type decision --about service:api --project backend
superaligned remember "Deploy services with zero-downtime rolling updates." --type procedure --about service:api --project backend
superaligned entity add project backend --attr owner=platform
superaligned list --about service:api
superaligned recall "How do we deploy services?" --project backend
```

Or call the HTTP API directly:

```bash
curl -fsS http://127.0.0.1:8787/v1/graphs/default/apply \
  -H 'Content-Type: application/json' \
  -d '{
    "idempotency_key": "quickstart-1",
    "operations": [
      {"op": "write", "content": "Use PostgreSQL as our primary database.", "category": "decision", "entity_ref": "service:api"},
      {"op": "write", "content": "Deploy services with zero-downtime rolling updates.", "category": "procedure", "entity_ref": "service:api", "origin": "explicit"}
    ]
  }'

curl -fsS http://127.0.0.1:8787/v1/graphs/default/search/lexical \
  -H 'Content-Type: application/json' \
  -d '{"text": "rolling updates"}'

curl -fsS http://127.0.0.1:8787/v1/recalls \
  -H 'Content-Type: application/json' \
  -d '{"prompt": "How do we deploy services?", "workspace": "backend", "strictWorkspace": true, "minRelevance": 0.42}'
```

Recall filters out cross-workspace memories by default when `workspace` is set (`strictWorkspace: true`, CLI `--strict-workspace=false` to broaden), drops low-signal matches below the minimum relevance threshold (`minRelevance`, default `0.42`, `0` disables) and stops at the first sharp relevance drop (a match scoring under 35% of the one ranked above it); memories reached over graph links, and same-session turns packed beside a match, are kept only when they pass the same floor themselves or are linked to an entity the question names, so a narrow question gets a short answer instead of a full budget, and excludes retired or archived items unless `includeArchived: true` (`--include-archived`) is passed.

For named graphs, schemas, and traversals, see [api.md](api.md), [tools.md](tools.md), and [sdks.md](sdks.md). From the CLI, switch active graphs with `superaligned graph create <name> --use`, `superaligned graph use <name>`, print it with `superaligned graph use`, and show or change settings with `superaligned config`.

## Connect an agent

```bash
superaligned connect --all
superaligned doctor
```

To connect one agent, run `superaligned connect <agent>` (for example, `superaligned connect claude-code`). The agents that work and MCP details are in [agents.md](agents.md). The schemas of the tools that agents see live in `crates/superaligned-engine/src/server/mcp/core.json`, and those of all tools in `tools.json` beside it.

## Run in the background

`superaligned start` keeps Superaligned running in the background: it starts at login using a launchd agent on macOS, a systemd user unit on Linux, or a per-user Task Scheduler logon task (with an `HKCU\...\Run` fallback when Task Scheduler access is restricted) on Windows. `superaligned stop` stops it, `superaligned start --again` restarts it, and `superaligned stop --remove` removes it. A login-time service does not start after a reboot until someone logs in; on Linux, `loginctl enable-linger` starts it at boot. With Personal Cloud, only the worker runs in the background, without a local server.

Use `superaligned status` and `superaligned doctor` to check where the server runs, whether PostgreSQL is ready, and which agents are connected.

## What `superaligned init` configures

`superaligned init` writes `~/.superaligned/config.toml` with `database_url` (interactively in a terminal, or non-interactively with `--yes`, keeping an existing file unless `--force` is passed) and `~/.superaligned/worker.toml` for the background capture and extraction worker. Engine keys are documented in [configuration.md](configuration.md); worker retrieval, injection, and async curator settings live in `~/.superaligned/worker.toml` and can be managed with `superaligned config` (see [worker.md](worker.md)).

## Personal Cloud and switching modes

To keep memories in Superaligned Cloud instead of local PostgreSQL, run `superaligned init` and choose "Superaligned Cloud", or skip that question:

```bash
superaligned init --cloud
```

Agents that are already connected to the local server are moved to the cloud, with their hooks. Most agents then sign in once by themselves; setup lists how, for example `/mcp` in Claude Code or `codex mcp login superaligned`. Agents that are installed but not connected are offered in a list. If the local server runs and holds memories that the cloud does not have yet, setup offers to copy them; the originals stay on this computer. `superaligned use cloud --copy` does the same later.

Sign-in opens the browser. Over SSH, or with `--no-browser`, it shows a page and a short code that you approve on any device. The session is kept in `~/.superaligned/cloud.json` and refreshes itself; if it ends, run `superaligned login` again. In CI, pass a personal API token with `--token-stdin`.

If no AI provider learns from your sessions yet, setup asks for one. "Superaligned Cloud" uses the provider connected in your account: session text is sent to Superaligned. Secrets that Superaligned recognizes are removed on this computer first. An installed agent CLI keeps using its own login. A provider that you chose before is kept, and with `--provider <name>` this is not asked; see [worker.md](worker.md) for the providers.

It also offers to keep the worker running in the background. Without the worker, no session is saved. With `--yes`, without a terminal, and on Windows, nothing is asked: the worker is installed and every detected agent is connected. `--no-service` leaves it out: run `superaligned start` later to start it.

To go back, run `superaligned init` and choose "This computer". Once both are set up, switch at any time without questions and without signing in again, and check the active mode and health:

```bash
superaligned use local
superaligned use cloud
superaligned status
```

If only the worker is installed, `superaligned use local` tells you how to set up and start the local server.
