---

name: superaligned
description: Connect and operate Superaligned as a persistent, deterministic, bitemporal knowledge graph memory across MCP, CLI, and native memory plugins for ZeroClaw, PicoClaw, IronClaw, Nanobot, Moltis, OpenHands, Hermes Agent, OpenClaw, and generic agents.
license: MIT
compatibility: Requires a local or remote Superaligned engine (HTTP API on port 8787 and Streamable HTTP MCP at /mcp) or the superaligned CLI. Works with ZeroClaw, PicoClaw, IronClaw, Nanobot, Moltis, OpenHands, Hermes Agent, OpenClaw, and any Streamable HTTP MCP or shell agent.
metadata: {"author": "Superaligned", "version": "0.1.0", "homepage": "https://superaligned.to", "repository": "https://github.com/superaligned-to/superaligned"}
---

# Superaligned Memory Skill

Use Superaligned as your durable, deterministic, bitemporal knowledge graph across sessions and projects. Superaligned stores named graphs in PostgreSQL with versioned ontologies, atomic apply batches, BM25 lexical search, structured queries, best-first graph traversal, and token-budgeted recall.

## Quick Install

Install the `superaligned` CLI, provision local PostgreSQL 18 (Docker-free and idempotent), start the background service on `127.0.0.1:8787`, and auto-connect detected harnesses:

```bash
curl -fsSL https://raw.githubusercontent.com/superaligned-to/superaligned/main/install.sh | SUPERALIGNED_NO_PROMPT=1 sh
export PATH="$HOME/.local/bin:$PATH"
superaligned init --yes
superaligned service install
superaligned connect --all
```

Verify the engine, worker, and effective feature toggles (`~/.superaligned/worker.toml`):

```bash
curl -fsS http://127.0.0.1:8787/healthz
curl -fsS http://127.0.0.1:8787/readyz
superaligned graph list
superaligned graph stats
superaligned worker status
superaligned config show
```

For authenticated servers (`auth_mode = "tokens"`), export `SUPERALIGNED_TOKEN` before running `superaligned connect` or CLI commands.

## Streamable HTTP MCP Configuration

Superaligned exposes 23 elemental memory, entity, graph, and ontology tools over Streamable HTTP MCP at `http://127.0.0.1:8787/mcp`.

Generic JSON MCP client configuration:

```json
{
  "mcpServers": {
    "superaligned": {
      "type": "http",
      "url": "http://127.0.0.1:8787/mcp"
    }
  }
}
```

When token authentication is enabled, include `"headers": { "Authorization": "Bearer ${SUPERALIGNED_TOKEN}" }`.

## Runtime Integration Recipes

### OpenClaw

Install the native memory plugin (`@superaligned/openclaw`) for exclusive memory slot ownership (`plugins.slots.memory: "superaligned"`) or companion mode alongside `memory-core`:

```bash
openclaw plugins install npm:@superaligned/openclaw --pin --force
openclaw plugins enable superaligned
openclaw config set plugins.slots.memory superaligned
openclaw config set plugins.entries.superaligned.hooks.allowConversationAccess true --strict-json
openclaw config set plugins.entries.superaligned.hooks.allowPromptModification true --strict-json
```

Use `openclaw config set plugins.entries.superaligned.config.mode companion` to run alongside `MEMORY.md`, or connect with the zero-npm `aclp` extension and Streamable HTTP MCP via `superaligned connect openclaw`. To backfill existing OpenClaw markdown files and sessions into Superaligned, run `superaligned import openclaw`.

### Hermes Agent

Install the native Python `MemoryProvider` plugin (`superaligned-hermes`, zero Node.js subprocesses) and enable it in `~/.hermes/config.yaml`:

```yaml
memory:
  provider: superaligned

mcp_servers:
  superaligned:
    url: http://127.0.0.1:8787/mcp
```

Place this skill in `~/.hermes/skills/superaligned/SKILL.md` so Hermes loads the operational rules alongside built-in `MEMORY.md` and `USER.md`.

### ZeroClaw

Configure Superaligned in ZeroClaw's `config.toml` over Streamable HTTP MCP with deferred tool loading:

```toml
[mcp]
enabled = true

[[mcp.servers]]
name = "superaligned"
transport = "http"
url = "http://127.0.0.1:8787/mcp"
deferred_loading = true
```

### PicoClaw

Register the Streamable HTTP MCP server using `picoclaw mcp add` or under `tools.mcp.servers` in PicoClaw's configuration:

```bash
picoclaw mcp add superaligned --transport http --url http://127.0.0.1:8787/mcp
```

### IronClaw

Register Superaligned as a native HTTP MCP server in IronClaw's MCP client configuration (outside the WASM tool sandbox) and install this skill into IronClaw's local skill directory or `ironhub`:

```toml
[mcp.servers.superaligned]
transport = "http"
url = "http://127.0.0.1:8787/mcp"
```

### Nanobot

Add Superaligned under `tools.mcpServers` in Nanobot's JSON configuration:

```json
{
  "tools": {
    "mcpServers": {
      "superaligned": {
        "url": "http://127.0.0.1:8787/mcp"
      }
    }
  }
}
```

### Moltis

Configure Streamable HTTP MCP and lifecycle hooks in `moltis.toml`:

```toml
[mcp.servers.superaligned]
transport = "http"
url = "http://127.0.0.1:8787/mcp"
```

Wire Moltis `BeforeLLMCall`, `AfterLLMCall`, `BeforeCompaction`, and `AfterAgentEnd` hooks via `[[hooks.hooks]]` or `HOOK.md` to query `/v1/graphs/{graph}/recalls` and emit ACLP events to `http://127.0.0.1:8788/aclp`.

### OpenHands

Add Superaligned to OpenHands `settings.json` MCP configuration, copy this skill into `.openhands/skills/superaligned/SKILL.md`, and optionally wire Claude-Code-compatible lifecycle hooks in `.openhands/hooks.json` (`SessionStart`, `UserPromptSubmit`, `PostToolUse`, `Stop`, `SessionEnd`).

### Generic CLI Agents

Any agent with shell access can call the `superaligned` CLI directly without MCP: use `remember`, `memory`, `entity`, and `config` for structured operations without hand-crafting raw JSON, or `graph` for low-level graph batches:

```bash
superaligned recall "How do we deploy services?" --workspace backend
superaligned remember "Deploy services with zero-downtime rolling updates." --type procedure --about service:api --workspace backend
superaligned memory list --about service:api --limit 10
superaligned memory correct mem-1 "Deploy services with blue-green cutovers."
superaligned entity add project backend --attr owner=platform
superaligned config show
superaligned config enable curator --restart
superaligned graph stats
superaligned graph search lexical "rolling updates" --limit 5
superaligned graph traverse node-1 --max-hops 2
superaligned graph apply '[{"op":"write","content":"Deploy services with rolling updates.","category":"procedure"}]'
superaligned worker status
superaligned import openclaw
```

Worker retrieval, injection, and async curator settings live in `~/.superaligned/worker.toml` and can be toggled with `superaligned config show|enable|disable|set|reset`.

## Multi-Graph Workflow

Isolate projects, teams, or environments in separate named graphs. Each graph has its own PostgreSQL schema, revision counter, ontology, and token scopes.

Graph selection precedence:

1. Explicit `--graph <name>` flag or tool `graph` parameter
2. `SUPERALIGNED_GRAPH` environment variable
3. `~/.superaligned/graph` file (managed by `superaligned graph use`)
4. `default`

Common multi-graph commands:

```bash
superaligned graph list
superaligned graph create ops --use
superaligned graph use ops
superaligned graph current
superaligned graph stats
```

## Ontology Profiles

When creating a graph (`graph_create` or `superaligned graph create`), select an ontology profile:

- `default`: bundled ontology with 10 memory categories (`fact`, `decision`, `preference`, `commitment`, `relationship`, `principle`, `moment`, `skill`, `procedure`, `correction`), 7 entity prefixes (`person`, `project`, `company`, `agent`, `tool`, `topic`, `resource`), 2 auxiliary node types (`turn`, `alias`), and 10 edge types (`about`, `co_occurs`, `supports`, `contradicts`, `elaborates`, `corrects`, `relation`, `source`, `part_of`, `depends_on`).
- `none`: schema-free graph accepting arbitrary node and edge types.
- `metamodel`: ontology-authoring graph used to define and version custom schemas.
- Pinned ontology (`{"graph": "<name>", "revision": <n>}`): binds a graph to a specific revision of another ontology graph.

Inspect, bind, or update a graph's ontology at runtime:

- `ontology_get` / `superaligned graph ontology get`
- `ontology_bind` / `superaligned graph ontology bind`
- `ontology_import` / `superaligned graph ontology import`

## Concrete Recall and Write Rules

### When to Recall

1. Call `recall` (or `superaligned recall "<question>"`) before answering questions about past architectural decisions, user preferences, deployment details, project history, or prior commitments.
2. Scope recall with `workspace` (`--workspace <ws>`). By default `strictWorkspace` is `true` (excluding memories scoped to other workspaces while keeping global memories); pass `strictWorkspace: false` (`--strict-workspace=false`) to fall back to a soft same-workspace ranking boost when searching across projects.
3. Tune the minimum relevance threshold with `minRelevance` (`--min-relevance <0..1>`, default `0.42`; pass `0` to disable threshold filtering when you want broader recall), and pass `includeArchived: true` (`--include-archived`) only when inspecting retired or archived memories.
4. Call `graph_stats` (or `superaligned graph stats`) for an overview of live node and edge counts grouped by type.
5. Call `search` when you have exact entity names, identifiers, repository names, or error strings.
6. Call `list` (with `about`, `workspace`, `type`, `where`, or `kind: "edges"`) for structured filtering and `get` to inspect a single node or edge by id.
7. Call `neighbors` from a node id or seed list returned by recall or search to inspect connected entities and `supports`, `contradicts`, or `corrects` edges.
8. Pass `as_of` or `revision` when auditing what was believed at an earlier point in time.

### When and How to Write

1. Persist durable knowledge with `remember` (or from the CLI via `superaligned remember`, `superaligned memory`, `superaligned entity`): architectural decisions, explicit user preferences, recurring procedures, factual corrections, and project commitments.
2. Always search (`search` or `recall`) before writing so you link to existing nodes or update outdated facts instead of creating duplicates.
3. Use `update`, `link`, `retract`, `entity_create`, and `entity_close` for single-step mutations, or `batch` for atomic multi-operation writes with `if_absent_by_hash`, `supersede_by_key`, `$ref_id` cross-references, and `idempotency_key` for safe retries.
4. Use `correct` (or `superaligned memory correct <old_id> <new_content>`) when superseding previously stored facts so the replacement memory, `corrects` edge, and retraction happen atomically and bitemporal history stays auditable.
5. Never write secrets, API keys, bearer tokens, passwords, raw stack dumps, or transient small talk to any graph.
