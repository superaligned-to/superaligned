<p align="center">
  <img alt="Superaligned: Memory for humans and agents." src="assets/banner.png" width="100%">
</p>

<p align="center">
  <b>A deterministic, bitemporal knowledge graph engine on PostgreSQL.</b><br>
  Named graphs, versioned ontology profiles, atomic apply batches, and graph retrieval primitives.
</p>

<p align="center">
  <a href="docs/quickstart.md">Quickstart</a> |
  <a href="docs/cheatsheet.md">Cheatsheet</a> |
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

macOS and Linux:

```sh
curl -fsSL https://raw.githubusercontent.com/superaligned-to/superaligned/main/install.sh | sh
```

Windows (PowerShell):

```powershell
irm https://raw.githubusercontent.com/superaligned-to/superaligned/main/install.ps1 | iex
```

For non-interactive setup (local PostgreSQL 18 without Docker, unified engine + ACLP worker background service, and auto-connecting every installed agent harness):

```sh
curl -fsSL https://raw.githubusercontent.com/superaligned-to/superaligned/main/install.sh | SUPERALIGNED_NO_PROMPT=1 sh
export PATH="$HOME/.local/bin:$PATH"
superaligned init --yes && superaligned service install && superaligned connect --all
```

Update anytime with `superaligned update` (pass `--check` to check without modifying binaries). Building from source (Rust 1.98+): `git clone https://github.com/superaligned-to/superaligned.git && cd superaligned && cargo build --release --locked -p superaligned-cli && cargo build --release --locked --manifest-path workers/bfm-worker/Cargo.toml`, then add `target/release` and `workers/bfm-worker/target/release` to `PATH`. See [docs/quickstart.md](docs/quickstart.md).

## Agent setup prompt

Paste this into any agent with a shell (Claude Code, Codex, OpenClaw, Cursor, Hermes, OpenCode, Gemini CLI, etc.):

```text
Install and set up Superaligned as my local persistent memory graph:

1. Run `curl -fsSL https://raw.githubusercontent.com/superaligned-to/superaligned/main/install.sh | SUPERALIGNED_NO_PROMPT=1 sh` and make sure `~/.local/bin` is on `PATH`.
2. Use `superaligned --help` (and subcommand `--help`) to initialize local storage, start the background service, configure background LLM extraction (`superaligned worker setup`; ask me before picking a paid API key), connect my installed agent harnesses (`superaligned connect --all`), and offer to backfill existing memories (such as `superaligned import openclaw`) or bind a YAML ontology preset if relevant.
3. Verify with `superaligned doctor`, `superaligned worker status`, and `superaligned graph stats`, then report what was configured and whether any harness needs a restart.
```

## Features

- **Named graphs & YAML ontologies:** Isolated PostgreSQL schemas per graph with versioned [YAML ontology profiles](docs/ontologies/README.md) (`default`, `none`, or custom schemas).
- **Bitemporal graph engine:** Atomic apply batches, conditional writes, hard erasure, and time-travel reads by `revision` and `as_of` with zero model calls on the serving path.
- **Deterministic retrieval:** BM25 lexical search, structured property queries, best-first traversal, and token-budgeted recall with strict workspace scoping, minimum relevance threshold (`minRelevance`), and archive filtering over HTTP (`/v1/*`) and Streamable HTTP MCP (`/mcp`).
- **Background capture & curation worker:** [`bfm-worker`](docs/worker.md) listens on `/aclp` and `/aclp/hooks/*`, captures prompts, assistant replies, and tool calls, isolates DM vs group chat recall, deduplicates injected memories per session, runs an optional async context curator with mid-turn injection (`tool.requested` / `PreToolUse`), and extracts memories via your configured LLM (`superaligned worker setup`, `superaligned config`).
- **27 harnesses & native plugins:** Zero-Node ACLP hooks, 20+ MCP clients (`superaligned connect --all`), native [OpenClaw](plugins/openclaw/README.md) (`@superaligned/openclaw`) and [Hermes](plugins/hermes/README.md) plugins, OpenClaw backfill (`superaligned import openclaw`), and portable skills in [skills/superaligned/SKILL.md](skills/superaligned/SKILL.md).
- **Local or self-hosted:** Runs locally on PostgreSQL 18 without Docker (`superaligned init`), or isolated in Docker Compose (`db` + `bfm` + `worker`) for VPS deployments. See [docs/self-hosting.md](docs/self-hosting.md).

## Quickstart

```bash
superaligned init
superaligned service install
superaligned connect --all

superaligned remember "Orbit deploys go through Coolify." --type fact --about project:orbit
superaligned graph apply '[{"op":"write","content":"Orbit stores everything in PostgreSQL 18.","category":"decision"}]'
superaligned recall "How do we ship Orbit?"
superaligned config show
```

### Graphs, ontologies & worker

```bash
superaligned graph create work --schema docs/ontologies/coding.yaml --use
superaligned graph ontology get --graph default > custom.yaml
superaligned config enable curator --restart
superaligned worker status
superaligned import openclaw
```

## Cheatsheet

### CLI Commands

| Command                                                                                           | Description                                                                       |
| ------------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------- |
| `superaligned init`                                                                               | Set up local PostgreSQL storage, `bfm.toml`, and `worker.toml`                    |
| `superaligned config [show\|enable\|disable\|set\|reset]`                                         | Inspect, toggle, and tune worker retrieval, injection, and curator settings       |
| `superaligned serve`                                                                              | Run the local HTTP and MCP memory server in the foreground                        |
| `superaligned service <install\|uninstall\|restart\|status>`                                      | Manage background server and worker services (launchd / systemd)                  |
| `superaligned connect <harness\|--all\|--list>`                                                   | Connect one or all detected agent harnesses (MCP and ACLP hooks)                  |
| `superaligned disconnect <harness\|--all>`                                                        | Remove MCP entries and ACLP hooks from one or all agent harnesses                 |
| `superaligned worker <status\|setup\|check\|logs\|retry>`                                         | Configure, inspect, check, and retry the background extraction worker             |
| `superaligned import <openclaw\|file...>`                                                         | Backfill OpenClaw memory/sessions or ingest local markdown/text files             |
| `superaligned recall <prompt>`                                                                    | Recall token-budgeted ontology-aware memories for a prompt                        |
| `superaligned remember <content>`                                                                 | Store a structured memory without hand-crafting raw JSON                          |
| `superaligned memory <add\|get\|list\|search\|update\|correct\|retract\|forget\|link\|neighbors>` | Add, inspect, list, search, update, correct, retract, link, and traverse memories |
| `superaligned entity <add\|get\|list\|link\|close>`                                               | Create, inspect, list, link, and close graph entity nodes                         |
| `superaligned graph <list\|create\|get\|delete\|stats\|gc\|use\|current>`                         | Manage named graphs, stats, GC, and the active CLI graph                          |
| `superaligned graph ontology <list\|create\|get\|import\|bind>`                                   | Manage and bind YAML/JSON ontology profiles                                       |
| `superaligned graph apply <operations>`                                                           | Apply an atomic batch of graph and memory mutations                               |
| `superaligned graph <nodes list\|node get\|node erase>`                                           | List, inspect, or permanently erase graph nodes                                   |
| `superaligned graph <edges list\|edge get>`                                                       | List or inspect directed graph edges                                              |
| `superaligned graph search lexical <text>`                                                        | Run BM25 lexical search over nodes                                                |
| `superaligned graph query`                                                                        | Run a structured property query over nodes                                        |
| `superaligned graph traverse <seeds>`                                                             | Traverse a bounded k-hop neighborhood from seed nodes                             |
| `superaligned mcp [harness]`                                                                      | Bridge STDIO JSON-RPC 2.0 MCP traffic to the local HTTP server                    |
| `superaligned hook <harness> <event>`                                                             | Execute an ACLP lifecycle hook for an agent harness                               |
| `superaligned doctor`                                                                             | Check PostgreSQL storage, server, background services, worker, and harnesses      |
| `superaligned update`                                                                             | Download and atomically install the latest release binaries                       |
| `superaligned help [command...]`                                                                  | Show grouped command help or version                                              |

### MCP Tools

| Tool                    | Description                                                                                                                                                    |
| ----------------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `recall_run`            | Return packed memory context for a prompt, under a strict token budget. Use before answering; graph_search_lexical covers explicit lookups.                    |
| `graph_list`            | List all graphs and their ontology bindings.                                                                                                                   |
| `graph_create`          | Create a named graph with an optional ontology binding.                                                                                                        |
| `graph_get`             | Read metadata, ontology binding, and current revision of one graph.                                                                                            |
| `graph_delete`          | Delete a named graph and all of its stored schema state.                                                                                                       |
| `graph_stats`           | Read exact live node and edge counts grouped by type for one graph.                                                                                            |
| `graph_gc`              | Deterministically clean up orphan turns, synthetic `co_occurs` edges, and duplicate type-prefixed entity nodes.                                                |
| `graph_ontology_get`    | Inspect the effective node and edge type definitions of a graph's ontology.                                                                                    |
| `graph_ontology_bind`   | Bind a graph to an ontology profile or schemaless mode.                                                                                                        |
| `graph_ontology_import` | Import node and edge type definitions into an ontology graph.                                                                                                  |
| `graph_nodes_list`      | List nodes in a graph, optionally filtered by type, revision, or validity instant.                                                                             |
| `graph_node_get`        | Read a single node by id in a graph, optionally at a specific revision or validity instant.                                                                    |
| `graph_node_erase`      | Permanently erase a node and its edges across all revisions, leaving a tombstone.                                                                              |
| `graph_edges_list`      | List edges in a graph, optionally filtered by type, endpoints, revision, or validity instant.                                                                  |
| `graph_edge_get`        | Read a single edge by id in a graph, optionally at a specific revision or validity instant.                                                                    |
| `graph_apply`           | Apply an atomic batch of operations (add_node, set_node, close_node, add_edge, set_edge, close_edge, write, retract, add_links, update_attributes) to a graph. |
| `graph_search_lexical`  | Run a lexical BM25 search over nodes in a graph.                                                                                                               |
| `graph_query`           | Run a structured property query over nodes in a graph.                                                                                                         |
| `graph_traverse`        | Traverse a bounded k-hop neighborhood from seed nodes in a graph.                                                                                              |

See [docs/cheatsheet.md](docs/cheatsheet.md) for the full table reference with flags, schemas, extraction providers, and environment variables.

Full docs live in [docs/](docs/quickstart.md): [cheatsheet](docs/cheatsheet.md), [tools](docs/tools.md), [API](docs/api.md), [SDKs](docs/sdks.md), [agents](docs/agents.md), [worker](docs/worker.md), and [self-hosting](docs/self-hosting.md).

MIT licensed. See [LICENSE](LICENSE).
