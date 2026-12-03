<p align="center">
  <img alt="Superaligned: Memory for humans and agents." src="assets/banner.png" width="100%">
</p>

<p align="center">
  <b>A deterministic, bitemporal knowledge graph engine on PostgreSQL.</b><br>
  Named graphs, versioned ontology profiles, atomic apply batches, and graph retrieval primitives.
</p>

<p align="center">
  <a href="docs/quickstart.md">Quickstart</a> |
  <a href="docs/agents.md">Agents</a> |
  <a href="docs/ontologies/README.md">Ontologies</a> |
  <a href="docs/api.md">API</a> |
  <a href="docs/sdks.md">SDKs</a> |
  <a href="docs/configuration.md">Configuration</a> |
  <a href="docs/self-hosting.md">Self-hosting</a>
  <br>
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-3559FF.svg"></a>
</p>

<p align="center">
  <sub>Works with</sub><br>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logos/works-with-dark.svg">
    <img alt="Works with Claude Code, Codex, OpenCode, OpenClaw, Hermes, Cursor, Gemini CLI, Copilot CLI, Kiro CLI, Amp, Cline CLI, Devin CLI, and Claude Desktop" src="assets/logos/works-with-light.svg" width="100%">
  </picture>
  <br>
  <sub>27 harnesses via zero-Node ACLP hooks, 20+ Streamable HTTP MCP clients, native OpenClaw &amp; Hermes plugins, and any SDK or HTTP caller.</sub>
</p>

## Install

```sh
curl -fsSL https://raw.githubusercontent.com/superaligned-to/superaligned/main/install.sh | sh
```

For non-interactive setup (local PostgreSQL 18 without Docker, unified engine + ACLP worker background service, and auto-connecting every installed agent harness):

```sh
curl -fsSL https://raw.githubusercontent.com/superaligned-to/superaligned/main/install.sh | SUPERALIGNED_NO_PROMPT=1 sh
export PATH="$HOME/.local/bin:$PATH"
superaligned init --yes && superaligned service install && superaligned connect --all
```

Update anytime with `superaligned update` (pass `--check` to check without modifying binaries). Building from source (Rust 1.98+): `git clone git@github.com:superaligned-to/superaligned.git && cd superaligned && cargo build --release --locked -p superaligned-cli`, then add `target/release` to `PATH`. See [docs/quickstart.md](docs/quickstart.md).

## Agent setup prompt (copy and paste)

Paste this into Claude Code, Codex, OpenCode, Cursor, Gemini CLI, OpenClaw, Hermes, Antigravity, or any agent with a shell:

```text
Install and connect Superaligned as my local persistent memory graph:

1. Install the binary non-interactively:
   curl -fsSL https://raw.githubusercontent.com/superaligned-to/superaligned/main/install.sh | SUPERALIGNED_NO_PROMPT=1 sh
   export PATH="$HOME/.local/bin:$PATH"
   Verify `superaligned --version` works. If `~/.local/bin` is not in the shell profile (`~/.zshrc` or `~/.bashrc`), add `export PATH="$HOME/.local/bin:$PATH"`.
   If a release binary is unavailable (unsupported platform or private checkout), clone the repo, run `cargo build --release --locked -p superaligned-cli`, and add `target/release` to PATH.

2. Initialize local PostgreSQL 18 (Docker-free, idempotent) and install the background service:
   superaligned init --yes
   superaligned service install

3. Verify the local engine is healthy:
   curl -fsS http://127.0.0.1:8787/healthz
   curl -fsS http://127.0.0.1:8787/readyz

4. Connect every detected agent harness (Streamable HTTP MCP + zero-Node ACLP hooks):
   superaligned connect --all
   If your own harness was not auto-detected, configure a Streamable HTTP MCP server named `superaligned` at `http://127.0.0.1:8787/mcp` (or load `skills/superaligned/SKILL.md`).

5. Verify CLI and recall work end to end:
   superaligned graph list
   superaligned recall "sanity check"

6. Optionally add a short note to your instruction file (`CLAUDE.md`, `AGENTS.md`, `GEMINI.md`, or local skills) reminding yourself to call `recall_run` (or `superaligned recall`) before answering project/history questions and `graph_apply` (or `superaligned graph apply`) when recording durable decisions, facts, preferences, or corrections.

Report back: installed version, `/healthz` and `/readyz` status, which harnesses were connected, and whether a restart is needed to load the MCP server or hooks.
```

## Without and with Superaligned

```text
> I'm about to add Redis for notify retries. Remind me why our job queue is a Postgres table?

Claude: I don't have context on your queue design. Redis with BullMQ gives you retries out of the box. Want me to set it up?
```

```text
> I'm about to add Redis for notify retries. Remind me why our job queue is a Postgres table?

Superaligned adds, before the model runs:
- The job queue is a Postgres table, not Redis, so an enqueue commits or rolls back together with the business write (10 Feb 2026)
- In June 2026 the team re-checked Redis streams and decided to stay on the Postgres jobs table; the revisit threshold is 10x current load (16 Jun 2026)

Claude: Your queue is a Postgres table so an enqueue commits with the business write, and you re-checked Redis streams in June and stayed. Want me to look at the retry backoff instead?
```

The injected lines are real output from a generated team store. The replies are examples.

## Quickstart

```bash
superaligned init --yes
superaligned service install
superaligned connect --all

superaligned graph apply '[{"op":"write","content":"Orbit deploys go through Coolify.","category":"fact"}]'
superaligned recall "How do we ship Orbit?"
superaligned recall "How do we ship Orbit?" --json
```

### Multiple graphs & ontology profiles

Create isolated named graphs, switch the active graph, and bind reusable ontology profiles (starter schemas ship in [docs/ontologies/](docs/ontologies/README.md)):

```bash
superaligned graph create work --use
superaligned graph current
superaligned graph use default

superaligned graph ontology list
superaligned graph ontology create coding --file docs/ontologies/coding.json
superaligned graph create repo --ontology coding --use
superaligned graph create personal --schema docs/ontologies/personal.json
superaligned graph ontology bind repo --ontology coding
```

## Architecture

Superaligned separates deterministic storage from model-driven extraction:

1. **Engine (`superaligned` / `bfm-server`):** A versioned, bitemporal graph database over PostgreSQL (`superaligned init` provisions local PostgreSQL 18 without Docker; pass `--docker` for a container or `--database-url <url>` for an external server). Serves HTTP (`/v1/*`) and Streamable HTTP MCP (`/mcp`), manages isolated named graphs, runs atomic apply batches, and executes retrieval and traversal with zero LLM or embedding calls. Embeddable in-process as `bfm-engine`.
2. **Ontology profiles:** Each graph pins a versioned schema of node types, edge types, properties, and constraints. Start from the bundled `default` ontology, start schema-free with `none`, create custom profiles from JSON or an existing graph, and safely advance bindings via `PUT /v1/graphs/{graph}/ontology`.
3. **ACLP worker & native plugins:** [`bfm-worker`](docs/worker.md) listens on `/aclp` and native HTTP hook routes (`/aclp/hooks/*`), injects recalled context before each turn, flushes spooled turns on idle, compaction, or session end, and routes workspaces to named graphs via `~/.superaligned/worker.toml`. Native memory plugins ship in [plugins/openclaw/](plugins/openclaw/README.md) (`@superaligned/openclaw-superaligned`) and [plugins/hermes/](plugins/hermes/README.md) (`superaligned-hermes`), alongside the portable `agentskills.io` skill in [skills/superaligned/SKILL.md](skills/superaligned/SKILL.md) and NanoClaw skill in [skills/nanoclaw/add-superaligned/SKILL.md](skills/nanoclaw/add-superaligned/SKILL.md).

## What the engine provides

- **Isolated named graphs.** `default` is created automatically, and `/v1/graphs` creates or drops additional graphs. Each graph has its own PostgreSQL schema, revision counter, ontology binding, and per-graph token scopes.
- **Atomic apply batches.** `POST /v1/graphs/{graph}/apply` commits conditional writes (`always`, `if_absent_by_hash`, `supersede_by_key`), node/edge creates, updates, and closes, retractions, links, and attribute patches in one revision with idempotency keys. `DELETE /v1/graphs/{graph}/nodes/{id}` hard-erases a node across all versions.
- **Bitemporal history.** Every mutation advances the graph `revision` (transaction time) and records `valid_at` / `invalid_at` (valid time). Reads, search, queries, and traversal accept `revision` and `as_of`.
- **Retrieval and graph primitives.** BM25 lexical search, structured property queries, best-first traversal, and token-budgeted recall (`POST /v1/recalls` and `POST /v1/graphs/{graph}/recalls`).
- **Model-free operation.** Superaligned makes zero external model calls while serving every graph, search, query, traversal, and recall endpoint.

Every MCP tool, CLI command, and HTTP route is documented in [docs/tools.md](docs/tools.md). Official TypeScript, Rust, and Python SDKs (with ACLP helpers) live under [docs/sdks.md](docs/sdks.md).

MIT licensed. See [LICENSE](LICENSE).
