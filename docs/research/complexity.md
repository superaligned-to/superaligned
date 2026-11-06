# Nevermem — complexity surface dossier (measured 2026-08-22, `main` @ b13c651b5)

Repo totals: **633,552 non-test TS LOC** across 4,546 `.ts` files (excl. node_modules/dist).
**1,576 test files.** `packages/remnic-core/src` alone: **1,722 `.ts` files / 1,029 non-test / 355,077 non-test LOC** (56% of the tree).

## 1. Config surface

| Source | Count |
|---|---|
| `openclaw.plugin.json` `configSchema.properties` — top-level keys | **775** |
| Same, incl. nested object keys (full tree) | **1,102** |
| Boolean-typed keys anywhere in the tree | **369** (33.5%) |
| `scripts/config-contract/parsed-keys.snapshot.json` (keys `parseConfig` actually reads) | **1,154** |
| `packages/remnic-core/src/config.ts` | **4,546 lines** |
| `docs/config-reference.md` | **2,164 lines** |

Only 41 of the 775 top-level entries are nested groups (327 keys total); the other **734 are bare
root-level scalars** like `qmdRecallCacheStaleTtlMs`.

Nested groups, by key count: `activity` 54, `connectors` 27, `wearables` 21, `dreams` 20,
`procedural` 17, `nativeKnowledge` 16, `fileHygiene` 15, `codingKnowledge` 14, `meetings` 11,
`location` 10, `agentAccessHttp`/`briefing`/`dreaming`/`trustScoreWeights` 8 each,
`driftDetection`/`semanticChunkingConfig` 7, `contradictionScan`/`heartbeat`/`deepRecall`/`replicaPeers` 6,
`dependencyPropagation` 5, then 20 groups of ≤4. **Total in groups: 327. Flat root keys: 775.**

Flat-key clusters worth naming (grep-counted prefixes in the schema):
`graphRecall*`/`graph*` ~45, `recall*` ~55, `qmd*` ~45, `extraction*` 30, `activeRecall*` 24, `localLlm*` 22,
`trust*`/`temporal*` 20, `cmc*` 18, `conversationIndex*` 16, `work*` 12, `semantic*` 12,
plus five near-identical `*RecallScanWindow*` 5-key blocks (targeted-fact, event-order,
focused-list, response-guidance, explicit-cue).

**Deployment-mode enums (the "one deployment mode" goal targets these):**
- `searchBackend`: `qmd | remote | noop | lancedb | meilisearch | orama` (default `qmd`) — **6 backends**
- `bridgeMode`: `embedded | delegate | auto` (default `embedded`)
- `captureMode`: `implicit | explicit | hybrid`; `triggerMode`: `smart | every_n | time_based`
- `memoryOsPreset`: `conservative | balanced | research | research-max | local-llm-heavy`
- `qmdSearchStrategy`: `hybrid | lex-vec | lex`; `qmdSubprocessStrategy`; `conversationIndexBackend`: `qmd | faiss`
- Base combinatorial space: 6 × 3 × 3 × 3 = **162 mode combinations** before any boolean.

**~19 load-bearing keys** (all the rest are tuning or feature gates): `memoryDir`, `workspaceDir`,
`defaultNamespace`, `namespacesEnabled`, `searchBackend`, `qmdEnabled`, `qmdCollection`, `qmdPath`,
`qmdMaxResults`, `model`, `openaiApiKey`, `openaiBaseUrl`, `maxMemoryTokens`, `recallBudgetChars`,
`bufferMaxTurns`, `bufferMaxMinutes`, `consolidateEveryN`, `extractionMinChars`, `debug`.

## 2. Compatibility layers (Engram → Remnic rename + hosts)

| Surface | Count |
|---|---|
| Files referencing `ENGRAM_` env vars | **82** |
| Distinct `ENGRAM_*` env var names | **47** |
| Files carrying BOTH `REMNIC_` and `ENGRAM_` (dual-chain files) | **34** |
| `readCompatEnv(primary, legacy)` call sites | **33** (defined **twice**, independently) |
| `LEGACY_PLUGIN_ID` references / files | **39 / 6** |
| Literal `engram` occurrences in non-test `.ts` | **880** |
| Distinct `"engram.*"` MCP tool names | **136** |
| Distinct `"remnic.*"` MCP tool names | **46** |
| `emitLegacyTools` / legacy-tool-alias sites | **48** |
| `@deprecated` markers | 12 |
| Files in `remnic-core/src` mentioning "legacy" / total mentions | **166 / 1,092** |

Concrete surfaces:
- `packages/remnic-core/src/plugin-id.ts:10-13` — `PLUGIN_ID = "openclaw-remnic"`,
  `LEGACY_PLUGIN_ID = "openclaw-engram"`, resolved as a 2-candidate array through
  `resolvePluginEntry` (slot → id → legacy id → flat-config fallback).
- `access-mcp-tool-names.ts:36` — `withToolAliases(tool, emitLegacyTools = true)` **doubles every MCP
  tool registration**. Canonical names are still `engram.*` (136); `remnic.*` is the minted alias.
  Threaded through `access-mcp.ts` at 8 sites (`:1944,:1991,:2022,:2112,:2144,:2177,:2196,:2223`).
- `packages/remnic-core/src/migrate/from-engram.ts` — **1,129 lines**, single-purpose rename migration.
- `packages/remnic-core/src/compat/` — 855 LOC (`checks.ts` 776 + codex fallbacks); `sdk-compat.ts` 85.
- `packages/shim-openclaw-engram/` — whole package exists only to re-export under the old plugin id (34 src LOC, 11 files).
- `spaces/index.ts:484-490` — 6-level memoryDir chain (`override > REMNIC_MEMORY_DIR > ENGRAM_MEMORY_DIR > standalone > OpenClaw > new`).
- `config.ts:433-457` — `OPENCLAW_REMNIC_ACCESS_TOKEN ?? OPENCLAW_ENGRAM_ACCESS_TOKEN`, three sites.
- On-disk legacy names still hardcoded: `.engram-archive` (`config.ts:1263`),
  `ENGRAM_INDEX.md` (`:1275`), collection `openclaw-engram-conversations` (`:2396`).

## 3. Host adapters

| Package | Non-test src | Files | Character |
|---|---|---|---|
| `packages/remnic-cli` | **25,776 LOC** | 64 | Not thin — owns 15 optional-package loaders, install/config flows |
| root `src/` (OpenClaw runtime wiring) | **12,171 LOC** | 227 | Legacy compat host entrypoints, still live |
| `packages/plugin-openclaw` | **8,717 LOC** | 31 | Real logic: `bridge.ts` (embedded/delegate/auto), hooks, config discovery |
| `packages/plugin-hermes` (Python) | **5,202 LOC** | 25 | Real logic: provider/client/config + 8 tool test suites |
| `packages/plugin-pi` | **3,698 LOC** | 8 | Medium: client, publisher, recall-timeout breaker |
| `packages/remnic-server` | **2,675 LOC** | 6 | Express + MCP SDK HTTP surface |
| `packages/hermes-provider` | **507 LOC** | 1 | Thin translation |
| `packages/shim-openclaw-engram` | **34 LOC** | 3 | Pure alias shim |
| `packages/plugin-codex` | **0 TS** | 20 assets | Not code: `bin/`, `hooks/`, `skills/`, `memories_extensions/` |
| `packages/plugin-claude-code` | **0 TS** | 20 assets | Not code: `hooks/`, `agents/`, `skills/`, one `mcp-server-stdio/server.js` |

**Thin/droppable:** shim-openclaw-engram, hermes-provider, plugin-codex, plugin-claude-code.
**Real logic:** plugin-openclaw, plugin-hermes, plugin-pi, remnic-cli, root `src/`. **38 packages
total** in `packages/` — 9 connectors, 7 importers, 2 exporters, 3 capture-native.

## 4. Dependency footprint

`@remnic/core` — **15 runtime deps**, 5 of them heavy/native:

| Dep | Weight | Load-bearing for FS-first? |
|---|---|---|
| `better-sqlite3@^12.6.2` | **native (gyp)** | Only `src/activity/` (screen-capture store) — droppable |
| `@lancedb/lancedb@^0.26.2` | **native, ~100MB** | Only `searchBackend: "lancedb"` — droppable |
| `apache-arrow@^18.1.0` | heavy JS | LanceDB companion — droppable |
| `@node-rs/argon2@^2.0.2` | **native** | `src/secure-store/` (3,243 LOC) — droppable |
| `node-gyp@^12.3.0` | **build toolchain as a runtime dep** | Droppable with the natives |
| `meilisearch@^0.46.0` | network client | `searchBackend: "meilisearch"` — droppable |
| `@orama/orama` + `@orama/plugin-data-persistence` | JS index | `searchBackend: "orama"` — droppable |
| `@honcho-ai/sdk@^2.0.0` | vendor SDK | One connector path — droppable |
| `cross-spawn@^7.0.6` | small | **Keep** — QMD subprocess |
| `openai@^6.0.0` | medium | **Keep** — extraction (Responses API) |
| `undici@^6.28.0` | medium | Keep or use built-in `fetch` on Node 20+ |
| `zod@^3.25.28` + `zod-to-json-schema` | small | **Keep** — extraction schemas |
| `@sinclair/typebox@^0.34.0` | small | Second schema lib alongside zod — consolidate |

`@remnic/server` — 4 deps: `@modelcontextprotocol/sdk`, `express@^4`, `express-rate-limit`, core.
`@remnic/cli` — 4 direct deps but **15 optional peerDependencies** (`@remnic/bench`, `export-weclone`,
6 importers, 3 wearable connectors, `capture-audio`, `plugin-openclaw`). `plugin-openclaw` — 3 deps.

**Minimal FS-first set: `openai`, `zod`, `zod-to-json-schema`, `cross-spawn`** (+`undici` pre-Node-20)
— 15 → 4-5 deps, and every native/gyp build disappears.

## 5. Top 25 largest non-test files in `packages/remnic-core/src`

| LOC | File | What it is |
|---:|---|---|
| 9,428 | `cli.ts` | Monolithic CLI command dispatcher for the whole core surface |
| 7,315 | `storage.ts` | Markdown+YAML memory file I/O, hash index, cache layers |
| 5,874 | `access-service.ts` | Shared service behind CLI/HTTP/MCP access surfaces |
| 5,764 | `explicit-cue-recall.ts` | One of five near-duplicate specialized recall scanners |
| 5,343 | `orchestration/recall-internal.ts` | Recall coordinator extracted from orchestrator |
| 4,546 | `config.ts` | `parseConfig` over ~1,154 keys with env/legacy fallbacks |
| 4,455 | `response-guidance-recall.ts` | Specialized recall scanner #2 |
| 4,061 | `connectors/index.ts` | Metadata-driven host-adapter registry (Codex, Claude Code, Cursor…) |
| 4,019 | `access-http.ts` | Express HTTP API surface |
| 3,979 | `orchestrator.ts` | Central recall/buffer/extract coordination (post-seam-extraction remainder) |
| 3,885 | `types.ts` | Shared interfaces for every subsystem |
| 3,030 | `orchestration/extraction-persist.ts` | Extraction→memory write pipeline incl. redaction (seam 16) |
| 2,932 | `qmd.ts` | QMD search client: subprocess + daemon, version gating |
| 2,928 | `targeted-fact-recall.ts` | Specialized recall scanner #3 |
| 2,816 | `event-order-recall.ts` | Specialized recall scanner #4 |
| 2,778 | `extraction.ts` | GPT extraction engine (OpenAI Responses API) |
| 2,753 | `access-mcp.ts` | MCP tool registry; every tool double-registered via `withToolAliases` |
| 2,632 | `offline-sync.ts` | Offline/cross-device sync |
| 2,501 | `operator-toolkit.ts` | Operator/admin ops surface |
| 2,299 | `namespaces/catalog.ts` | Multi-tenant namespace catalog + last-write markers |
| 1,843 | `native-knowledge.ts` | Native/OS knowledge ingestion |
| 1,725 | `relay/mission.ts` | Relay mission coordination |
| 1,722 | `compounding/engine.ts` | Compounding-memory synthesis engine |
| 1,600 | `orchestration/recall-search-pipeline.ts` | Search-pipeline coordinator (seam 19) |
| 1,599 | `temporal-index.ts` | On-disk temporal + tag indexes in `state/` |

The five `*-recall.ts` scanners total **~16,000 LOC**, each with an identical 5-key config block.
## 6. Test / CI apparatus

- **1,576 test files** repo-wide. By package: `remnic-core` **693**, root `tests/` **532**,
  `bench` 130, `remnic-cli` 49, `capture-audio` 22, `coding-graph` 20, `capture-screen` 18,
  `plugin-openclaw` 17, `bench-ui` 8, `plugin-pi` 7, `remnic-server` 5.
- **`scripts/`: 103 entries** — 63 `.mjs`, 13 `.ts`, 11 `.sh`, 7 subdirs (`config-contract/`,
  `lifecycle-matrix/`, …). Notable: `check-ratchets`, `check-envelope-belt.mjs`,
  `validate-config-contract.ts`, `config-contract/extract-parsed-keys.ts`, `pr-threads.mjs`,
  `pr-merge-ready.sh`, `pr-wait-settled.sh`, `review-rounds.mjs`, `review-round-gate.mjs`,
  `agent-checkpoint.mjs`, `dev-worktree.sh`, `gh-pr-create-stagger.sh`.
- **61 npm scripts**, 12 of them `check*`: `check:ratchets`, `check:pre-push`, `check:regex-safety`,
  `check:docs-parity`, `check:openclaw-plugin-sync`, `check:openclaw-sdk-surface(:required)`,
  `check:hook-runner-sync`, `check:hook-grep-targets`, `check:last-recall-json-load`,
  `check-types`, `check-config-contract`.
- **22 GitHub workflows.** Product CI (11): `ci.yml`, `codeql.yml`, `gitleaks.yml`,
  `dependency-review.yml`, `container.yml`, `release-and-publish.yml`, `hermes-python.yml`,
  `capture-native-helper.yml`, `bench-smoke.yml`, `eval-benchmark-gate.yml`, `runner-smoke.yml`.
  **Process/review machinery (10 of 22):** `ai-review-gate.yml`, `ai-review-gate-neutralizer.yml`,
  `review-round-dispatch.yml`, `review-thread-guard.yml`, `check-unsticker.yml`,
  `pr-scope-budget.yml`, `changelog-guard.yml`, `release-drafter.yml`,
  `openclaw-plugin-security.yml`, `bench-exploit-audit.yml`, `amb-beam-remnic.yml`.
## 7. `packages/remnic-core/src/*/` by non-test LOC

```
32,263 (57 f) orchestration/     10,519 (30) storage/        9,455 (19) coding/
12,902 (21 f) connectors/         9,217 (27) wearables/      9,090 (103) activity/
 8,365 (27 f) support-passport/   8,334 (22) maintenance/    4,836  (9) namespaces/
 4,487 (21 f) transfer/           4,120  (9) correction/     3,798 (17) meetings/
 3,292 (12 f) search/             3,243 (10) secure-store/   3,103 (18) location/
 2,655 (11 f) chat/               2,642  (5) peers/          2,554 (10) lcm/
 2,536  (2 f) compounding/        2,221  (5) contradiction/  2,165  (3) relay/
 2,158  (7 f) review/             2,060  (9) procedural/     1,836 (18) shared-context/
 1,694  (3 f) console/            1,519  (3) reconcile/      1,482 (20) dedup/
 1,324  (6 f) binary-lifecycle/   1,209  (8) utils/          1,200  (1) spaces/
 1,158  (1 f) lifecycle/          1,129  (4) session-summaries/ 1,129 (1) migrate/
 1,097  (6 f) conversation-index/ 1,097  (4) work/           1,074  (5) preferences/
 1,011  (8 f) cli/                  939  (1) admin/            855  (4) compat/
   827  (1 f) message-parts/        805  (6) replay/           763  (4) testing/
   723  (2 f) network/              705  (2) surfaces/         627  (6) taxonomy/
   620  (5 f) security/             618  (5) training-export/  605  (6) memory-extension/
   604  (7 f) okf/                  601  (1) scopes/           590  (1) curation/
   566  (6 f) enrichment/           550  (1) projection/       541  (1) onboarding/
   518  (2 f) routing/              506  (2) importers/        442  (4) bulk-import/
   435  (4 f) memory-extension-host/ 355 (7) adapters/         354  (5) runtime/
   333  (1 f) sync/                 309  (4) standup/          148  (1) storage-contract/
```
63 subdirs; top 8 = **100,145 LOC (28%** of core src). Loose top-level `.ts` files in `src/`
carry the remaining ~155k LOC across ~700 files.
