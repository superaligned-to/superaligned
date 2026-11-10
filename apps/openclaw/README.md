# memory OpenClaw plugin

An OpenClaw memory-slot plugin that reaches the memory daemon's local ACLP endpoint over HTTP. It never spawns memory. Hooks go over ACLP; the memory provider runtime reads the daemon's loopback REST API (`GET /v1/memories`, `GET /v1/memories/{id}`, `GET /v1/health`) and never writes through it.

`pnpm --filter @superaligned-to/memory-openclaw build` bundles `src/index.ts` with `@superaligned/aclp` into one dependency-free file, `crates/memory-cli/assets/openclaw/index.mjs`. The Rust installer embeds that file. `test/bundle.test.ts` fails when the committed file is not a fresh build.

## Mapping

| OpenClaw               | ACLP                                                                                                                        |
| ---------------------- | --------------------------------------------------------------------------------------------------------------------------- |
| `registerService` stop | flushes queued notifications, waiting up to 2 s                                                                             |
| `before_prompt_build`  | one `input.submitted` request with `currentUserMessage ?? prompt`; returns `{prependContext}` wrapped in `<memory-context>` |
| `agent_end` (success)  | `input.submitted` notification with the last user message, unless the recall already carried it                             |
| `before_compaction`    | `session.ended` notification, which makes the daemon extract the session's buffered turns before the context shrinks        |
| `session_end`          | `session.ended`, except reason `compaction`, which sends nothing (`before_compaction` already flushed)                      |

The ACLP session id is OpenClaw's `sessionId`, falling back to `sessionKey`. The daemon binds the namespace. Incognito sessions are skipped.

## Memory provider runtime

`registerMemoryCapability({ providerRuntime })` gives OpenClaw's Gateway `memory.search` (v2), `memory.get` and `memory.status` a record-based provider (`src/memory.ts`):

| Member         | Behavior                                                                                                                                                                                                                                                 |
| -------------- | -------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `capabilities` | sources `["memory"]`, no pagination, no candidates, no project filter. Automatic trigger recall stays with the `before_prompt_build` hook, so nothing is injected twice                                                                                  |
| `search`       | `GET /v1/memories?q=&limit=` (1 to 50, default 5). Hits carry a provider-scoped reference `{providerId: "memory", id}`, the memory text as `excerpt` and a `memory:<id>` citation. memory ranks without scores, so `minScore` is reported as not applied |
| `get`          | `GET /v1/memories/{id}`, line-windowed with `from` and `lines`. Other providers' references, revisioned references and ids that are not `mem-<hex>` are `not_found`                                                                                      |
| `health`       | `GET /v1/health`: `ready`, or `unavailable` with no host details                                                                                                                                                                                         |

Authorization is conservative. An operator reads. A session reads only under an owner-private audience for the same agent. A host authority or a conversation audience gets no hits and a warning from `search`, and an error from `get`. Every call re-checks `assertCurrent()` and the abort signal, and is bounded by `timeoutMs`.

The REST endpoint is `apiUrl`. It defaults to the loopback host one port below `aclpUrl` (8788 gives 8787), which is how the daemon pairs its two ports. A remote `aclpUrl` has no default: set `apiUrl`, which sends no credentials. Without one, `health` reports `unavailable` and `search` fails with an error the host shows.

The host's `providerRuntime` is on OpenClaw `main` but not in a release as of `2026.11.3`, and older hosts ignore the field, so `openclaw.compat.pluginApi` is unchanged. The pre-compaction flush uses the `before_compaction` hook and not `providerFlushPlanResolver`. The resolver's tools arm needs plugin-owned persistence tools and a model turn, and the daemon already extracts from the buffered turns.


Config (`plugins.entries.memory.config`): `aclpUrl` (default `http://127.0.0.1:8788/aclp`), `apiUrl` (derived from `aclpUrl`, see above) and `timeoutMs` (1 to 9000, default 8000), which keeps a recall under the 15 s hook budget.

## Pins

- OpenClaw gateway: `openclaw/openclaw` at `27875c27cd14bb8dc488077f18edda5e1b7f98f3` (2026-10-21, `package.json` version `2026.10.5`). `openclaw.compat.pluginApi` is `>=2026.10.5`.
- ACLP client: `@superaligned/aclp` `0.1.0`, exact, devDependency of this package only; the bundle inlines it.
- rolldown `1.2.14`, exact, devDependency of this package only. It declares no install lifecycle scripts, which the dependency guard requires (GEN-EP-008); esbuild declares a `postinstall` and is rejected for that reason.

## Citations, re-verified at the pinned gateway commit

The plan cited `src/plugins/manifest.ts:212-214`. That file does not exist at the pinned commit. The facts it supported hold in the files below.

| Fact                                                                                         | Source                                                                                        |
| -------------------------------------------------------------------------------------------- | --------------------------------------------------------------------------------------------- |
| `register(api)`, `api.on`, `api.pluginConfig`                                                | `src/plugins/plugin-definition.types.ts:11-29`, `src/plugins/plugin-api.types.ts:223,454-458` |
| `registerService({id, start, stop})`                                                         | `src/plugins/plugin-api.types.ts:308-312`, `src/plugins/plugin-registration.types.ts:458-465` |
| `registerMemoryCapability(cap)`, every field optional                                        | `src/plugins/plugin-api.types.ts:443`, `src/plugins/registry-contribution-types.ts:354-369`   |
| `before_prompt_build` event and result, `currentUserMessage`, `prependContext`               | `src/plugins/hook-before-agent-start.types.ts:22-35`                                          |
| `before_prompt_build` 15 s budget; `agent_end` 30 s; both need conversation access           | `src/plugins/hook-types.ts:111-125`, `docs/plugins/hooks/reference.md:93-95`                  |
| `prependSystemContext` capped at 25% of the window; use `prependContext` for turn material   | `docs/plugins/hooks/prompt-and-session.md:82-92`                                              |
| `agent_end` event `{runId, messages, success}`                                               | `src/plugins/hook-types.ts:320-326`                                                           |
| `session_end` event and reasons, including `compaction`                                      | `src/plugins/hook-types.ts:648-658`, `docs/plugins/hooks/reference.md:202-203`                |
| Hook context `sessionKey`, `sessionId`                                                       | `src/plugins/hook-agent-context.types.ts:26-34`                                               |
| `plugins.entries.<id>.hooks.allowConversationAccess=true` for non-bundled plugins            | `docs/plugins/hooks/reference.md:224-228`                                                     |
| Incognito session keys                                                                       | `packages/session-url-contract/src/session-key.ts:6-13`                                       |
| Manifest: `configSchema` required, `kind: "memory"`, `plugins.slots.memory`                  | `docs/plugins/manifest.md:221,227,453`                                                        |
| `package.json` `openclaw.extensions` and `openclaw.compat.pluginApi`                         | `docs/plugins/manifest/package-json.md:35,48`                                                 |
| `openclaw config set` needs the gateway stopped; `--strict-json`                             | `docs/cli/config.md:12-19,242`                                                                |
| Reference memory plugin: incognito skip, `agent_end` capture, `session_end` compaction no-op | `extensions/memory-lancedb/index.ts:474-482,573-577`                                          |

## Activation (O9)

The installer runs these when `openclaw` is on `PATH`, with `HOME` set to the install home. `config set` refuses while the gateway runs; on the first refusal the installer prints the remaining commands instead.

```sh
openclaw config set plugins.slots.memory '"memory"' --strict-json
openclaw config set plugins.entries.memory.enabled true --strict-json
openclaw config set plugins.entries.memory.hooks.allowConversationAccess true --strict-json
openclaw config set plugins.entries.memory.config '{"aclpUrl":"<memory ACLP endpoint>"}' --strict-json
```

## Not verified here

OpenClaw is not installed on the machine this was built on. The plugin is tested against a stub `api` and an aclp-ts callback server, and against a real `memory serve` (`test/bridge.test.ts`, skipped without a built binary). The manual checks on the pinned gateway are still open: `openclaw plugins inspect memory --runtime --json` lists the hooks unblocked and the memory capability; `openclaw doctor` is clean; stopping the gateway flushes pending notifications.
