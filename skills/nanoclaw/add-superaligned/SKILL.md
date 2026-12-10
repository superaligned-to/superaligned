---

name: add-superaligned
description: Transform a NanoClaw installation to connect containerized Claude Agent SDK, Codex, or Cursor runners to a host Superaligned knowledge graph over Streamable HTTP MCP, host URL forwarding, and container lifecycle hooks.
license: MIT
compatibility: Designed for NanoClaw hosts running Docker or Apple Containers with a host Superaligned engine on port 8787 and optional ACLP worker on port 8788.
metadata: {"author": "Superaligned", "version": "0.1.0", "homepage": "https://superaligned.to", "repository": "https://github.com/superaligned-to/superaligned", "runtime": "nanoclaw"}
---

# NanoClaw `/add-superaligned` Transformation Skill

Apply this transformation to wire Superaligned deterministic, bitemporal knowledge graph memory into a NanoClaw workspace while preserving NanoClaw's container isolation and existing `CLAUDE.md` and `USER.md` files.

## Architecture

NanoClaw executes each group's agent (Claude Agent SDK, Codex, or Cursor) inside an ephemeral container. Superaligned runs on the host and serves:

- HTTP API and Streamable HTTP MCP on `:8787` (`/v1/...`, `/mcp`)
- Optional ACLP lifecycle receiver (`superaligned-worker`) on `:8788` (`/aclp`)

Containers reach the host services through forwarded host URLs and scoped bearer tokens rather than mounting PostgreSQL sockets directly into containers.

## Step 1: Prepare Superaligned on the Host

Install and start Superaligned on the NanoClaw host:

```bash
curl -fsSL https://raw.githubusercontent.com/superaligned-to/superaligned/main/install.sh | SUPERALIGNED_NO_PROMPT=1 sh
export PATH="$HOME/.local/bin:$PATH"
superaligned init --yes
superaligned service install
```

Verify host health:

```bash
curl -fsS http://127.0.0.1:8787/healthz
curl -fsS http://127.0.0.1:8787/readyz
```

Because containers connect over the host container bridge rather than container loopback (`127.0.0.1` inside a container is the container itself), configure `auth_mode = "tokens"` in `~/.superaligned/config.toml` when binding Superaligned to a container bridge interface, mint a dedicated NanoClaw token with scoped graph grants, and store it in `SUPERALIGNED_TOKEN`:

```toml
listen_address = "0.0.0.0"
listen_port = 8787
auth_mode = "tokens"
```

Create one graph per NanoClaw group (or a shared `nanoclaw` graph) so group conversations stay isolated:

```bash
superaligned graph create nanoclaw --ontology default
```

## Step 2: Configure Host URL Forwarding into Containers

Expose the host endpoints to NanoClaw containers via environment variables in NanoClaw's container launcher:

| Environment Variable    | macOS (Docker Desktop / Apple Containers) | Linux (Docker)                          |
| ----------------------- | ----------------------------------------- | --------------------------------------- |
| `SUPERALIGNED_URL`      | `http://host.docker.internal:8787`        | `http://host.docker.internal:8787`      |
| `SUPERALIGNED_ACLP_URL` | `http://host.docker.internal:8788/aclp`   | `http://host.docker.internal:8788/aclp` |
| `SUPERALIGNED_GRAPH`    | `nanoclaw` (or group graph name)          | `nanoclaw` (or group graph name)        |
| `SUPERALIGNED_TOKEN`    | Scoped bearer token from host env         | Scoped bearer token from host env       |

Host networking notes:

- On Linux Docker, pass `--add-host=host.docker.internal:host-gateway` when launching the NanoClaw container so `host.docker.internal` resolves to the host bridge gateway.
- On macOS Apple Containers, pass the host gateway IP in `SUPERALIGNED_URL` and `SUPERALIGNED_ACLP_URL` if `host.docker.internal` is not mapped automatically.
- Never bake `SUPERALIGNED_TOKEN` into container images or `CLAUDE.md`; inject it only at container runtime via environment variables or NanoClaw's secret forwarding path.

## Step 3: Wire Streamable HTTP MCP Inside the Container Runner

Update NanoClaw's container agent-runner MCP server dictionary (`container/agent-runner/src/index.ts` or equivalent MCP config builder) to register `superaligned` over Streamable HTTP whenever `SUPERALIGNED_URL` is present:

```ts
const superalignedUrl = process.env.SUPERALIGNED_URL?.replace(/\/+$/, "");
const superalignedToken = process.env.SUPERALIGNED_TOKEN?.trim();

const mcpServers: Record<string, unknown> = {
  ...existingMcpServers,
  ...(superalignedUrl
    ? {
        superaligned: {
          type: "http",
          url: `${superalignedUrl}/mcp`,
          ...(superalignedToken ? { headers: { Authorization: `Bearer ${superalignedToken}` } } : {}),
        },
      }
    : {}),
};
```

Allow the Superaligned MCP tools in the container runner's tool allowlist:

- `mcp__superaligned__recall`
- `mcp__superaligned__search`
- `mcp__superaligned__remember`
- `mcp__superaligned__get`
- `mcp__superaligned__list`
- `mcp__superaligned__update`
- `mcp__superaligned__correct`
- `mcp__superaligned__link`
- `mcp__superaligned__neighbors`
- `mcp__superaligned__entity_create`
- `mcp__superaligned__entity_close`
- `mcp__superaligned__batch`
- `mcp__superaligned__ontology_get`

Keep destructive/admin tools (`graph_delete`, `forget`, `graph_gc`) excluded from untrusted group containers unless explicitly required.

## Step 4: Integrate Claude Agent SDK Hooks Inside NanoClaw Containers

In NanoClaw's Claude Agent SDK `query({ options: { hooks } })` configuration, wire lightweight fail-open hooks so every turn automatically recalls relevant context before the model runs and emits lifecycle events to the host ACLP endpoint:

1. `UserPromptSubmit`: POST the prompt to `${SUPERALIGNED_URL}/v1/graphs/${SUPERALIGNED_GRAPH}/recalls` with `limit: 8`, `withMemories: true`, and a tight timeout (for example `2000` ms). If memories are returned, return `{ hookSpecificOutput: { hookEventName: "UserPromptSubmit", additionalContext } }`.
2. `PostToolUse`: emit a non-blocking ACLP `tool.finished` notification to `${SUPERALIGNED_ACLP_URL}` for mutating tools (`Write`, `Edit`, `Bash`).
3. `Stop`: emit `input.submitted` and `model.finished` turn notifications to `${SUPERALIGNED_ACLP_URL}`.
4. `PreCompact`: emit `context.compaction.requested` to `${SUPERALIGNED_ACLP_URL}` so spooled turns flush to the host graph before the container compacts its context window.
5. `SessionEnd`: emit `session.ended` to `${SUPERALIGNED_ACLP_URL}`.

All container hooks MUST fail open: catch network errors and timeouts, log to container stderr, and return empty hook output so container sessions keep running if the host engine is restarting.

## Step 5: Update Group `CLAUDE.md` Instructions

Append a short memory section to the NanoClaw group `CLAUDE.md` (keeping `CLAUDE.md` and `USER.md` intact as local scratchpads):

```markdown
## Persistent Memory (Superaligned)

- Call `recall` before answering questions about earlier group decisions, preferences, or project state.
- Call `search` and `neighbors` to inspect connected entities before making changes.
- Call `remember` and `correct` (or `batch` for multi-operation writes) to record durable decisions, preferences, and corrections. Search first and supersede outdated facts instead of creating duplicates.
- Never write secrets, credentials, or raw tokens to the graph.
```

## Step 6: Verification

Run these checks after applying the transformation:

1. Host health:

```bash
curl -fsS http://127.0.0.1:8787/healthz
curl -fsS http://127.0.0.1:8787/readyz
```

1. Container-to-host reachability (run inside a NanoClaw container shell):

```bash
curl -fsS "${SUPERALIGNED_URL}/healthz"
```

1. Authenticated recall and write smoke test against the configured graph:

```bash
curl -fsS -X POST "${SUPERALIGNED_URL}/v1/graphs/${SUPERALIGNED_GRAPH:-nanoclaw}/apply" \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${SUPERALIGNED_TOKEN}" \
  -d '{"operations":[{"op":"write","content":"NanoClaw container connected to Superaligned.","category":"fact"}]}'

curl -fsS -X POST "${SUPERALIGNED_URL}/v1/graphs/${SUPERALIGNED_GRAPH:-nanoclaw}/recalls" \
  -H "Content-Type: application/json" \
  -H "Authorization: Bearer ${SUPERALIGNED_TOKEN}" \
  -d '{"prompt":"Is NanoClaw connected to Superaligned?","limit":4,"withMemories":true}'
```

1. Confirm MCP tool discovery returns `recall` and `remember` inside a NanoClaw session, and confirm `PreCompact` delivers `context.compaction.requested` to the host ACLP endpoint when a session compacts.
