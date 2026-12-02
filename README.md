<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/banner-dark.png">
    <img alt="Superaligned: deterministic, bitemporal knowledge graph engine" src="assets/banner-light.png" width="100%">
  </picture>
</p>

<p align="center">
  <b>A deterministic, bitemporal knowledge graph engine on PostgreSQL.</b><br>
  Named graphs, versioned ontologies, atomic apply batches, and graph retrieval primitives.
</p>

<p align="center">
  <a href="docs/quickstart.md">Quickstart</a> ·
  <a href="docs/agents.md">Agents</a> ·
  <a href="docs/api.md">API</a> ·
  <a href="docs/sdks.md">SDKs</a> ·
  <a href="docs/configuration.md">Configuration</a> ·
  <a href="docs/self-hosting.md">Self-hosting</a>
  <br>
  <a href="LICENSE"><img alt="License: MIT" src="https://img.shields.io/badge/license-MIT-blue.svg"></a>
</p>

<p align="center">
  <sub>Works with</sub><br>
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/logos/works-with-dark.svg">
    <img alt="Works with Claude Code, Codex, OpenCode, OpenClaw, OMP, Cursor, Gemini CLI, Copilot CLI, Kiro CLI, Amp, Cline CLI, Devin CLI and Claude Desktop" src="assets/logos/works-with-light.svg" width="100%">
  </picture>
  <br>
  <sub>and any MCP client, SDK, or HTTP caller.</sub>
</p>

## Two parts

Superaligned is deterministic graph storage and retrieval; model-driven extraction is an API client:

1. **Engine (`superaligned` / `bfm` compat alias / `bfm-server`):** A versioned, bitemporal graph database over PostgreSQL (`superaligned init` provisions local PostgreSQL 18 by default without Docker; pass `--docker` for a container or `--database-url <url>` for an external server). Serves HTTP and MCP, manages isolated named graphs, runs atomic apply batches, and executes retrieval and traversal. Never calls an LLM or embedding model. Embeddable in-process as a Rust library (`bfm-engine`).
2. **Ontology:** Each graph carries its own versioned schema of node types, edge types, properties, and constraints. Start from the bundled `default` ontology, start schema-free with `none`, copy from another graph, or import and export JSON definitions through `/v1/graphs/{graph}/ontology`.

Extraction runs outside the engine. [`bfm-worker`](docs/worker.md) is the reference extractor: a separate program on the public API that reads agent activity and writes through `/v1/graphs/{graph}/apply`.

## What the engine provides

- **Isolated named graphs.** `default` is created automatically, and `/v1/graphs` creates or drops additional graphs. Each graph has its own PostgreSQL schema, revision counter, ontology, and per-graph token scopes.
- **Atomic apply batches.** `POST /v1/graphs/{graph}/apply` commits conditional writes (`always`, `if_absent_by_hash`, `supersede_by_key`), node/edge creates, updates, and closes, retractions, links, and attribute patches in one revision with idempotency keys. `DELETE /v1/graphs/{graph}/nodes/{id}` hard-erases a node across all versions.
- **Bitemporal history.** Every mutation advances the graph `revision` (transaction time) and records `valid_at` / `invalid_at` (valid time). Reads, search, queries, and traversal accept `revision` and `as_of`.
- **Retrieval and graph primitives.** BM25 lexical search, structured property queries, best-first traversal, and token-budgeted recall (`POST /v1/recalls` and `POST /v1/graphs/{graph}/recalls`).
- **Model-free operation.** Superaligned makes zero external model calls while serving every graph, search, query, traversal, and recall endpoint.

To verify recall-cache behavior on a disposable PostgreSQL database (set `BFM_TEST_DATABASE_URL`):

```sh
cargo test --locked -p bfm-tests --test service_recall_cache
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
git clone git@github.com:superaligned-to/superaligned.git && cd superaligned
cargo build --release --locked -p superaligned-cli
export PATH="$PWD/target/release:$PATH"

superaligned init    # interactive setup (PG18, background service, agents) -> ~/.superaligned/bfm.toml
superaligned serve   # engine on that PostgreSQL, no LLM required

superaligned graph apply '[{"op":"write","content":"Orbit deploys go through Coolify.","category":"fact"}]'
superaligned recall "How do we ship Orbit?"
superaligned recall "How do we ship Orbit?" --json
superaligned graph --help   # every graph command, the same set MCP clients get
```

Every MCP tool, its `superaligned` command (`bfm` remains available as a compatibility alias), and its HTTP route: [docs/tools.md](docs/tools.md). `superaligned connect <harness>` configures `claude-code`, `openclaw`, `codex`, `cursor`, `opencode`, `gemini-cli`, `plasma`, and `antigravity` directly over HTTP MCP.

`install.sh` installs a release binary once the repository is public. See [docs/quickstart.md](docs/quickstart.md) for setup details, agent setup, and background services.

MIT licensed. See [LICENSE](LICENSE).
