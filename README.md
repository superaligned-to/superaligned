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

## Features

- **Named graphs & YAML ontologies:** Isolated PostgreSQL schemas per graph with versioned [YAML ontology profiles](docs/ontologies/README.md) (`default`, `none`, or custom schemas).
- **Bitemporal graph engine:** Atomic apply batches, conditional writes, hard erasure, and time-travel reads by `revision` and `as_of` with zero model calls on the serving path.
- **Deterministic retrieval:** BM25 lexical search, structured property queries, best-first traversal, and token-budgeted recall over HTTP (`/v1/*`) and Streamable HTTP MCP (`/mcp`).
- **Background capture worker:** [`bfm-worker`](docs/worker.md) listens on `/aclp` and `/aclp/hooks/*`, captures prompts, assistant replies, and tool calls, isolates DM vs group chat recall, and extracts memories via your configured LLM (`superaligned worker setup`).
- **27 harnesses & native plugins:** Zero-Node ACLP hooks, 20+ MCP clients (`superaligned connect --all`), native [OpenClaw](plugins/openclaw/README.md) (`@superaligned/openclaw`) and [Hermes](plugins/hermes/README.md) plugins, OpenClaw backfill (`superaligned import openclaw`), and portable skills in [skills/superaligned/SKILL.md](skills/superaligned/SKILL.md).
- **Local or self-hosted:** Runs locally on PostgreSQL 18 without Docker (`superaligned init`), or isolated in Docker Compose (`db` + `bfm` + `worker`) for VPS deployments. See [docs/self-hosting.md](docs/self-hosting.md).

## Quickstart

```bash
superaligned init
superaligned service install
superaligned connect --all

superaligned graph apply '[{"op":"write","content":"Orbit deploys go through Coolify.","category":"fact"}]'
superaligned recall "How do we ship Orbit?"
```

### Graphs, ontologies & worker

```bash
superaligned graph create work --schema docs/ontologies/coding.yaml --use
superaligned graph ontology get --graph default > custom.yaml
superaligned worker status
superaligned import openclaw
```

Full docs live in [docs/](docs/quickstart.md): [tools](docs/tools.md), [API](docs/api.md), [SDKs](docs/sdks.md), [agents](docs/agents.md), [worker](docs/worker.md), and [self-hosting](docs/self-hosting.md).

MIT licensed. See [LICENSE](LICENSE).
