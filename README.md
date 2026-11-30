<p align="center">
  <picture>
    <source media="(prefers-color-scheme: dark)" srcset="assets/banner-dark.png">
    <img alt="BFM: Blazingly Fast Memory" src="assets/banner-light.png" width="100%">
  </picture>
</p>

<p align="center">
  <b>A deterministic, bitemporal knowledge graph engine on PostgreSQL.</b><br>
  Named graphs, versioned ontologies, atomic apply batches, and graph retrieval primitives.
</p>

<p align="center">
  <a href="docs/quickstart.md">Quickstart</a> ·
  <a href="docs/demo.md">Demo</a> ·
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

BFM is deterministic graph storage and retrieval; model-driven extraction is an API client:

1. **Engine (`bfm` / `bfm-server`):** A versioned, bitemporal graph database over PostgreSQL (PostgreSQL with `pgvector`: `bfm init` runs one in Docker locally, anything else takes a URL). Serves HTTP and MCP, manages isolated named graphs, runs atomic batch of operationses, and executes retrieval, traversal, projections, and community detection. Never calls an LLM; embeddings are optional. Embeddable in-process as a Rust library (`bfm-service` / `bfm-store`).
2. **Ontology:** Each graph carries its own versioned schema of node types, edge types, properties, and constraints. Start from the bundled `default` ontology, start schema-free with `none`, copy from another graph, or import and export JSON definitions through `/v1/graphs/{graph}/ontology`.

Extraction runs outside the engine. [`bfm-worker`](docs/worker.md) is the reference extractor: a separate program on the public API that reads agent activity and writes through `/v1/graphs/{graph}/apply`.

## What the engine provides

- **Isolated named graphs.** `default` is created automatically, and `/v1/graphs` creates or drops additional graphs. Each graph has its own PostgreSQL schema, revision counter, ontology, vector spaces, projections, community runs, and per-graph token scopes.
- **Atomic apply batches.** `POST /v1/graphs/{graph}/apply` commits conditional writes (`always`, `if_absent_by_hash`, `supersede_by_key`), node/edge creates, updates, and closes, retractions, links, and attribute patches in one revision with idempotency keys. `DELETE /v1/graphs/{graph}/nodes/{id}` hard-erases a node and its vectors across all versions.
- **Bitemporal history.** Every mutation advances the graph `revision` (transaction time) and records `valid_at` / `invalid_at` (valid time). Reads, search, queries, projections, and graph algorithms accept `revision` and `as_of`.
- **Retrieval and graph primitives.** Lexical search, vector search (server-embedded or caller-supplied vectors), weighted hybrid search, structured property queries, best-first traversal, shortest-path discovery, Personalized PageRank, named subgraph projections, derived Leiden community runs with evolution tracking, and token-budgeted recall (`POST /v1/recalls`).
- **Model-free operation.** With embeddings left off (the default), BFM makes zero external model calls while serving every graph, search, query, traversal, projection, community, and keyword-recall endpoint.

## PostgreSQL recall latency

| Records | p50 ms | p95 ms | p50 limit (ms) | p95 limit (ms) |
| ------- | ------ | ------ | -------------- | -------------- |
| 10,000  | 21.18  | 25.39  | 26             | 31             |
| 30,000  | 24.12  | 27.98  | 29             | 34             |
| 100,000 | 35.83  | 43.28  | 43             | 52             |
| 150,000 | 45.57  | 51.54  | 55             | 62             |

Measured on November 25, 2026, on BFM `ce1b023` and an Apple M4 with 16 GiB RAM. PostgreSQL 18.6 with pgvector 0.8.7 ran in a Docker VM with 4 CPUs and 5.8 GiB RAM. This synthetic workload uses 64-dimensional hash embeddings and a 4,000-token budget, with no network model calls. Each row times 70 sequential service calls (14 prompts, five measured passes after one warmup pass). Timings exclude seeding and HTTP. Provisional limits allow 20% above this run, rounded up to whole milliseconds.

To reproduce, set `BFM_TEST_DATABASE_URL` to a disposable PostgreSQL database with `pgvector` and schema creation rights:

```sh
CARGO_PROFILE_DEV_OPT_LEVEL=1 CARGO_PROFILE_DEV_CODEGEN_UNITS=16 \
  cargo run --locked -q -p bfm-tests --example postgres_recall_latency
```

To verify correction, supersession, and recall-cache behavior on the same disposable database without a live LLM provider:

```sh
cargo test --locked -p bfm-tests \
  --test curation_correction --test curation_note_corrections --test service_recall_cache
```

## Without and with BFM

```text
> I'm about to add Redis for notify retries. Remind me why our job queue is a Postgres table?

Claude: I don't have context on your queue design. Redis with BullMQ gives you retries out of the box. Want me to set it up?
```

```text
> I'm about to add Redis for notify retries. Remind me why our job queue is a Postgres table?

BFM adds, before the model runs:
- The job queue is a Postgres table, not Redis, so an enqueue commits or rolls back together with the business write (10 Feb 2026)
- In June 2026 the team re-checked Redis streams and decided to stay on the Postgres jobs table; the revisit threshold is 10x current load (16 Jun 2026)

Claude: Your queue is a Postgres table so an enqueue commits with the business write, and you re-checked Redis streams in June and stayed. Want me to look at the retry backoff instead?
```

The injected lines are real output from a generated team store. The replies are examples. [More examples](docs/demo.md).

## Quickstart

```bash
git clone git@github.com:superaligned-to/bfm.git && cd bfm
cargo build --release --locked -p bfm-cli
export PATH="$PWD/target/release:$PATH"

bfm init             # PostgreSQL in Docker, writes ~/.bfm/bfm.toml
bfm serve            # engine on that PostgreSQL, no LLM required

bfm graph apply '[{"op":"write","content":"Orbit deploys go through Coolify.","category":"fact"}]'
bfm recall "How do we ship Orbit?" --trace
bfm tools            # every recall and graph command, the same set MCP clients get
```

Every MCP tool, its `bfm` command and its HTTP route: [docs/tools.md](docs/tools.md).

`install.sh` installs a release binary once the repository is public. See [docs/quickstart.md](docs/quickstart.md) for setup details, agent setup, and background services.

MIT licensed. See [LICENSE](LICENSE).
