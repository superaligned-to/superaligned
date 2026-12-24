# `@superaligned/openclaw`

Native OpenClaw memory plugin backed by the Superaligned deterministic, bitemporal knowledge graph (`@superaligned/sdk`) and ACLP hooks.

## Modes

The plugin supports both OpenClaw memory integration modes in a single package:

- **`exclusive` (default)**: occupies `plugins.slots.memory: "superaligned"` via `api.registerMemoryCapability(...)` (`promptBuilder`, `flushPlanResolver`, `runtime`, `recallToolNames`).
- **`companion`**: runs alongside `memory-core` (`MEMORY.md`) via `api.registerMemoryPromptSupplement(...)` and `api.registerMemoryCorpusSupplement(...)`.

Both modes wire:

- Lifecycle hooks (`api.on(...)`):
  - `before_prompt_build`: runs token-budgeted recall via `POST /v1/graphs/{graph}/recalls` (isolating group and channel chats into `openclaw:group:<channel>:<peer_or_session>` when `allowDmInGroups` is `false`), returns `{ prependContext }` when memories match, and forwards the prompt to ACLP capture with `capture_only=1`.
  - `after_tool_call`: forwards tool executions and scope metadata to ACLP capture with `capture_only=1`.
  - `llm_output`: forwards model output text, usage, and scope metadata to ACLP capture with `capture_only=1`.
  - `agent_end`: forwards turn completion and assistant responses to ACLP capture with `capture_only=1`.
  - `before_compaction`: flushes spooled turns before compaction via `capture_only=1`.
  - `session_end`: closes the session and flushes buffered turns via `capture_only=1`.
- Native tools (`api.registerTool(...)` with tool factory context and `parameters` JSON Schema):
  - `superaligned_recall`
  - `superaligned_search`
  - `superaligned_traverse`
  - `superaligned_apply`

All recall and lifecycle hooks fail open: if the Superaligned HTTP API or ACLP endpoint is unreachable, the plugin logs a warning and never interrupts OpenClaw turns.

## Install

Start Superaligned locally (HTTP API on `127.0.0.1:8787`, ACLP worker on `127.0.0.1:8788/aclp`), then enable the plugin in OpenClaw:

```bash
openclaw plugins install npm:@superaligned/openclaw --pin --force
openclaw plugins enable superaligned
openclaw config set plugins.slots.memory superaligned
openclaw config set plugins.entries.superaligned.hooks.allowConversationAccess true --strict-json
openclaw config set plugins.entries.superaligned.hooks.allowPromptModification true --strict-json
```

The plugin is published on npm, not ClawHub. OpenClaw installs from ClawHub by default, so the `npm:` prefix is required; `--force` confirms the non-ClawHub source and replaces an existing install, and `--pin` records the exact resolved version.

OpenClaw 2026.8.1 and later ask you to accept what the plugin may do. Without a terminal, for example in a script, the install stops there. Read the list it prints, then add `--accept-capabilities`. OpenClaw 2026.12.20 lists the four tools through its `tool_search`.

If the agent uses a restricted tool profile (for example `tools.profile: "coding"`), the four `superaligned_*` tools are registered but hidden from the agent until the plugin id is allowed. Add `superaligned` to `agents.entries.<id>.tools.alsoAllow` for one agent, or to `tools.alsoAllow` for all agents.

If an earlier `superaligned connect openclaw` installed the legacy `aclp` extension (`~/.openclaw/extensions/aclp`), remove it so tools and hooks do not register twice. `openclaw plugins uninstall aclp` refuses it because it was copied in rather than installed by OpenClaw. Run `superaligned connect openclaw` again once the native plugin is enabled, which removes the extension directory and `plugins.entries.aclp`; `superaligned disconnect openclaw` removes them too.

To run in companion mode alongside `memory-core`:

```bash
openclaw config set plugins.entries.superaligned.config.mode companion
```

## Configuration

Settings resolve in order: plugin config, environment variable, default.

| Option            | Environment variable                                   | Default                      | Description                                                         |
| ----------------- | ------------------------------------------------------ | ---------------------------- | ------------------------------------------------------------------- |
| `url`             | `SUPERALIGNED_URL`                                     | `http://127.0.0.1:8787`      | Superaligned HTTP API base URL                                      |
| `aclpUrl`         | `SUPERALIGNED_ACLP_URL`                                | `http://127.0.0.1:8788/aclp` | ACLP endpoint URL for turn capture and flushes                      |
| `graph`           | `SUPERALIGNED_GRAPH`                                   | `default`                    | Target Superaligned named graph                                     |
| `token`           | `SUPERALIGNED_TOKEN`                                   | none                         | Bearer token for authenticated Superaligned API (and ACLP fallback) |
| `aclpToken`       | `SUPERALIGNED_ACLP_TOKEN`, `SUPERALIGNED_WORKER_TOKEN` | none                         | Optional bearer token for ACLP hook endpoints                       |
| `allowDmInGroups` | `SUPERALIGNED_ALLOW_DM_IN_GROUPS`                      | `false`                      | Allow DM memories during group/channel recalls when `true`          |
| `mode`            | `SUPERALIGNED_OPENCLAW_MODE`                           | `exclusive`                  | `exclusive` or `companion`                                          |
| `flush`           | `SUPERALIGNED_OPENCLAW_FLUSH`                          | `file`                       | `file` writes a pre-compaction flush plan, `off` disables it        |
| `recallLimit`     | `SUPERALIGNED_RECALL_LIMIT`                            | `8`                          | Max memories returned per recall (1 to 50)                          |
| `timeoutMs`       | `SUPERALIGNED_TIMEOUT_MS`                              | `5000`                       | Per-request timeout in ms (100 to 60000)                            |

On Personal Cloud, leave `token` out. The plugin then reads the `superaligned login` session from `~/.superaligned/cloud.json` for each request whose URL is on the same origin, and runs `superaligned status` to refresh it before it expires or after a 401. `superaligned connect openclaw` removes a token that an earlier version stored.

## Development

```bash
cd plugins/openclaw
pnpm install
pnpm run check
```

## Support and License

- Issues and source: [superaligned-to/superaligned](https://github.com/superaligned-to/superaligned) ([issue tracker](https://github.com/superaligned-to/superaligned/issues))
- Support: <support@superaligned.to>
- Security reports: see [SECURITY.md](https://github.com/superaligned-to/superaligned/blob/main/SECURITY.md)
- Changelog: [CHANGELOG.md](CHANGELOG.md)

MIT licensed. See [LICENSE](LICENSE).
