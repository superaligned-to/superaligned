# `@superaligned/openclaw-superaligned`

Native OpenClaw memory plugin backed by the Superaligned deterministic, bitemporal knowledge graph (`@superaligned/sdk`) and ACLP (`@superaligned/aclp`).

## Modes

The plugin supports both OpenClaw memory integration modes in a single package:

- **`exclusive` (default)**: occupies `plugins.slots.memory: "superaligned"` via `api.registerMemoryCapability(...)` (`promptBuilder`, `flushPlanResolver`, `runtime`, `publicArtifacts`).
- **`companion`**: runs alongside `memory-core` (`MEMORY.md`) via `api.registerMemoryPromptSupplement(...)` and `api.registerMemoryCorpusSupplement(...)`.

Both modes wire:

- Lifecycle hooks (`api.on(...)`):
  - `before_prompt_build`: runs token-budgeted recall via `POST /v1/graphs/{graph}/recalls` and returns `{ prependContext }` when memories match.
  - `agent_end`: emits `input.submitted` and `model.finished` turns to the ACLP endpoint.
  - `before_compaction`: emits `context.compaction.requested` to flush spooled turns before compaction.
  - `session_end`: emits `session.ended`.
- Native tools (`api.registerTool(...)` with `promptGuidance`):
  - `superaligned_recall`
  - `superaligned_search`
  - `superaligned_traverse`
  - `superaligned_apply`

All recall and lifecycle hooks fail open: if the Superaligned HTTP API or ACLP endpoint is unreachable, the plugin logs a warning and never interrupts OpenClaw turns.

## Install

Start Superaligned locally (HTTP API on `127.0.0.1:8787`, ACLP worker on `127.0.0.1:8788/aclp`), then enable the plugin in OpenClaw:

```bash
openclaw plugins install @superaligned/openclaw-superaligned
openclaw plugins enable superaligned
openclaw config set plugins.slots.memory superaligned
openclaw config set plugins.entries.superaligned.hooks.allowConversationAccess true --strict-json
openclaw config set plugins.entries.superaligned.hooks.allowPromptInjection true --strict-json
```

To run in companion mode alongside `memory-core`:

```bash
openclaw config set plugins.entries.superaligned.config.mode companion
```

## Configuration

Settings resolve in order: plugin config, environment variable, default.

| Option        | Environment fallback                    | Default                      | Description                                    |
| ------------- | --------------------------------------- | ---------------------------- | ---------------------------------------------- |
| `url`         | `SUPERALIGNED_URL`, `BFM_URL`           | `http://127.0.0.1:8787`      | Superaligned HTTP API base URL                 |
| `aclpUrl`     | `SUPERALIGNED_ACLP_URL`, `BFM_ACLP_URL` | `http://127.0.0.1:8788/aclp` | ACLP endpoint URL for turn capture and flushes |
| `graph`       | `SUPERALIGNED_GRAPH`, `BFM_GRAPH`       | `default`                    | Target Superaligned named graph                |
| `token`       | `SUPERALIGNED_TOKEN`, `BFM_TOKEN`       | none                         | Bearer token for authenticated servers         |
| `mode`        | `SUPERALIGNED_OPENCLAW_MODE`            | `exclusive`                  | `exclusive` or `companion`                     |
| `recallLimit` | `SUPERALIGNED_RECALL_LIMIT`             | `8`                          | Max memories returned per recall (1 to 50)     |
| `timeoutMs`   | `SUPERALIGNED_TIMEOUT_MS`               | `5000`                       | Per-request timeout in ms (100 to 60000)       |

## Development

```bash
cd plugins/openclaw
pnpm install
pnpm run check
```
