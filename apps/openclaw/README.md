# memory OpenClaw plugin

An OpenClaw memory-slot plugin that reaches memory over ACLP. It spawns `memory aclp serve` once per gateway and speaks ACLP to it over stdio. It never calls the memory HTTP API.

`pnpm --filter @superaligned-to/memory-openclaw build` bundles `src/index.ts` with the vendored SDK into one dependency-free file, `crates/memory-cli/assets/openclaw/index.mjs`. The Rust installer embeds that file and the Node installer reads it. `test/bundle.test.ts` fails when the committed file is not a fresh build.

## Mapping

| OpenClaw                       | ACLP                                                                                                                                                                           |
| ------------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------------------------------ |
| `registerService` start / stop | spawn `[bin, "aclp", "serve"]` with `PATH` and `HOME` only; stop closes stdin and waits up to 2 s                                                                              |
| `before_prompt_build`          | one `context/resolve` with `current_task = currentUserMessage ?? prompt`; returns `{prependContext}` wrapped in `<memory-context>`; receipt `unknown`, or `aborted` on timeout |
| `agent_end` (success)          | `message.received` with the last user message                                                                                                                                  |
| `session_end`                  | `session.ended`, except reason `compaction`, which sends nothing                                                                                                               |
| `context/changed`              | the host drops in-flight resolves of older generations (CSP-036)                                                                                                               |

The ACLP session id is OpenClaw's `sessionId`, falling back to `sessionKey`. The scope is `{kind: "project", id: namespace}`: one namespace per gateway (O14). Incognito sessions are skipped. Events go out only when the server grants events-v1 and the event type. Phase 2 (`providerRuntime` search, Active Memory) is deferred (O15).

Config (`plugins.entries.memory.config`): `bin` (default `memory` on `PATH`), `namespace` (default `default`), `maxItems` (1 to 50, default 8), `timeoutMs` (1 to 9000, default 8000). The bridge initialize waits at most 5 s, so connect plus resolve stays under the 15 s hook budget.

## Pins

- OpenClaw gateway: `openclaw/openclaw` at `27875c27cd14bb8dc488077f18edda5e1b7f98f3` (2026-10-21, `package.json` version `2026.10.5`). `openclaw.compat.pluginApi` is `>=2026.10.5`.
- ACLP SDK: `vendor/aclp-sdk.mjs` is a rolldown bundle of `@superaligned/aclp-{host,client,transport-stdio,protocol,server}` 0.1.0 built from context-server-protocol `1389f3f` (branch `main`). Its first line names the commit. `vendor/aclp-sdk.d.mts` types the subset the plugin uses. The server exports are used only by the test fake and are tree-shaken out of the plugin.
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
openclaw config set plugins.entries.memory.config.namespace '"<namespace>"' --strict-json
openclaw config set plugins.entries.memory.config.bin '"<abs memory>"' --strict-json
```

The Node installer omits the `bin` step: it has no Rust binary to name, so the plugin uses `memory` from `PATH`.

## Not verified here

OpenClaw is not installed on the machine this was built on. The plugin is tested against a stub `api` and a fake ACLP server (`test/fake-memory.mjs`), and against a real `memory aclp serve` with a stub memory HTTP server (`test/bridge.test.ts`, skipped without a built binary). The manual checks on the pinned gateway are still open: `openclaw plugins inspect memory --runtime --json` lists the hooks unblocked and the memory capability; `openclaw doctor` is clean; stopping the gateway ends the bridge.
