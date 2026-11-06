# Nevermem dossier — retrieval & context-injection path

All paths relative to `/Users/rhighs/repos/remnic/packages/remnic-core/src/`.

## 1. End-to-end recall path

Public entry -> giant single method -> section assembly.

1. `Orchestrator.recall(prompt, sessionKey, options)` — `orchestrator.ts:2314`.
   Delegates via `invokeRecall` (`orchestrator.ts:2301`) to
   `RecallEntryCoordinator.recall` (`orchestration/recall-entry.ts:62`).
   `xrayCapture: true` detours through `runRecallWithXrayCapture` (`orchestrator.ts:2374`).
2. `Orchestrator.recallInternal` (`orchestrator.ts:2911`) -> `RecallInternalCoordinator.recallInternal`
   (`orchestration/recall-internal.ts:116`). **This one method is ~5,200 lines** (file is 5,343).
   Marked phases: `// --- Phase 1: Launch ALL independent data fetches in parallel ---`
   (`recall-internal.ts:686`), `// --- Wait for core sections then bounded enrichment ---` (:2781),
   `// --- Phase 2: Assemble sections in correct order ---` (:3041), timings (:4899).
3. Query policy / mode planning:
   - `buildRecallQueryPolicy(prompt, sessionKey, ...)` — `recall-internal.ts:237` (`recall-query-policy.ts`).
   - `planRecallMode(prompt)` — `recall-internal.ts:307` (`intent.ts`); modes `no_recall|minimal|full|graph_mode`.
   - LLM planner `resolveRecallModeDecisionAsync` (`recall-planner-llm.ts`), default OFF.
4. Seed search (fan-out, parallel, per section): `deps.fetchQmdMemoryResultsWithArtifactTopUp(...)`
   — `recall-internal.ts:2138`, implemented at `orchestration/recall-search-pipeline.ts:274`
   (`RecallSearchPipelineCoordinator`, 1,600 lines). Sibling seeds launched in the same phase:
   `searchCausalTrajectories` (:1282), `searchHarmonicRetrieval` (:1522), `searchVerifiedEpisodes` (:1614),
   `searchVerifiedSemanticRules` (:1704), `buildEntityRecallSection` (:999),
   `runDirectAgent`/`runTemporalAgent` (:2081/:2108, `retrieval-agents.ts`).
5. Merge + namespace/path filters: `mergeGraphExpandedResults(...)` — `recall-internal.ts:3690`;
   then namespace filter (:3699) and `isGenericRecallExcludedPath` (:3704, artifact isolation).
6. Graph expansion: gated by `recallMode === "graph_mode" || isFullModeGraphAssist`
   (`recall-internal.ts:3710-3718`), `graphAssistMinSeedResults` default 3;
   implementation in `orchestration/graph-recall-coordinator.ts` (661 lines) + `graph-recall-seam.ts`.
7. Policy filters: `deps.filterSearchResultsForRecall(...)` — `recall-internal.ts:3840`
   (impl `recall-search-pipeline.ts:1298`). Removes forgotten / lifecycle-filtered /
   superseded / as_of-invalid / dream / procedural.
8. Boost: `deps.boostSearchResults(...)` — `recall-internal.ts:3863` (impl `recall-search-pipeline.ts:1356`).
   Recency + access-count + temporal/tag scoring.
9. Rerank (optional, default off): `rerankLocalOrNoop` -> `reorderByRankedKeys`
   — `recall-internal.ts:3877-3894` (`rerank.ts:1`). Only `rerankProvider === "local"` runs;
   `"cloud"` logs "reserved/experimental in v2.2.0; skipping rerank" (`recall-internal.ts:3898`).
   Extra rerank stages live in `orchestration/recall-rerank-coordinator.ts`:
   `applyMemoryWorthRerank`, `applyTrustScoreRerank` (called from `orchestrator.ts:3488/3499`).
10. MMR diversification + cap: `RecallRerankCoordinator.diversifyAndLimitRecallResults`
    (`recall-rerank-coordinator.ts:656`) -> `applyMmrToQmdResults` (:679) ->
    `reorderRecallResultsWithMmr` (`recall-mmr.ts:502` -> `applyMmrToCandidates` :98).
    Per-section MMR; `recallMmrTopN` default 40, `recallMmrLambda` default 0.7.
    Cap happens after filtering (`appliedResults` slice at `recall-rerank-coordinator.ts:648`).
11. Fallback ladder when hot QMD yields nothing: `searchEmbeddingFallback`
    (`recall-search-pipeline.ts:541`), `searchQueryAwareFallback` (:552),
    `applyColdFallbackPipeline` (:562) — called from `recall-internal.ts:4202, 4483, 4656, 4712`.
    `recallSource` is one of `none|hot_qmd|hot_embedding|cold_fallback|recent_scan`
    (`recall-internal.ts:250-256`).
12. Token budgeting + assembly: `deps.assembleRecallSections(...)` — `recall-internal.ts:4944`
    (impl `orchestration/recall-section-coordinator.ts:266`).
13. Formatting: `orchestration/recall-result-formatter.ts` (`RecallResultFormatter`, :191), one
    `formatXResults` per section type (`formatQmdResults` :249, `formatHarmonicRetrievalResults` :335).
14. Final string: `boundRecallContextComposition` + `composeRecallContext`
    (`recall-internal.ts:4960-4963`, `recall-context-composition.ts`), header
    `MEMORY_CONTEXT_HEADER = "## Memory Context (Remnic)"` (`recall-context-composition.ts:29`).
15. Injection into the host prompt happens outside core: OpenClaw adapter
    `packages/plugin-openclaw/src/delegate-runtime.ts:448` registers `before_prompt_build`
    and returns only `prependSystemContext`.

Note: `retrieval.ts` (104 lines) is NOT the pipeline — only `expandQuery` and
`applyRuntimeRetrievalPolicy`. The pipeline lives in `orchestration/`.

## 2. Search backends

Factory: `search/factory.ts`. `config.searchBackend ?? "qmd"`; allow-list at `config.ts:3161`:
`["qmd","remote","noop","lancedb","meilisearch","orama"]`.

| backend | file | status |
|---|---|---|
| `qmd` (**default**) | `qmd.ts` (2,932 lines) | real, the production path |
| `noop` | `search/noop-backend.ts` | real, disables search |
| `remote` | `search/remote-backend.ts` | HTTP REST proxy, optional |
| `lancedb` | `search/lancedb-backend.ts` (24 KB) | real, optional |
| `meilisearch` | `search/meilisearch-backend.ts` (12 KB) | real, optional |
| `orama` | `search/orama-backend.ts` (33 KB) + `orama-cjk-tokenizer.ts` | real, optional |
| FAISS | `conversation-index/faiss-adapter.ts` | conversation index only, not memory recall |

**No SQLite-FTS memory backend** (SQLite FTS exists only in `activity/`, desktop capture).
All backends implement `SearchBackend` (`search/port.ts:92`).

QMD itself is two transports inside one client: **daemon HTTP** and **CLI subprocess**.
`QmdClient.search` (`qmd.ts:1909`) probes the daemon (`maybeProbeDaemon`), keys a short-lived
result cache by `${qmdSearchStrategy}:${qmdSubprocessStrategy}:collection:n:options:query`
(`qmd.ts:1932-1941`), then `searchViaDaemon` if `daemonAvailable` and deliberately **does not**
fall back to the subprocess on daemon failure (`qmd.ts:1955-1960` comment: subprocess `qmd query`
pegs CPU on 75K+ file collections). Cold tier is a second collection: `qmdColdCollection` /
`qmdColdMaxResults` / `qmdColdTierEnabled` (default `false`, `config.ts:1612`).

## 3. Graph-assisted recall — wired vs. not

**Feeds the hot recall path:**
- `orchestration/graph-recall-coordinator.ts` (661) + `graph-recall-seam.ts` — the actual expansion,
  called at `recall-internal.ts:3690` and gated at :3710.
- `graph.ts` (1,192) — Multi-Graph Memory: three JSONL edge graphs (`entity`/`time`/`causal`) under
  `<memoryDir>/state/graphs/`, fail-open writes. Consumed by the coordinator; also by CLI/dashboard.
- `entity-retrieval.ts` (1,197) — `buildEntityRecallSection` at `recall-internal.ts:999`. Real section.
- `harmonic-retrieval.ts` (439) — `searchHarmonicRetrieval` at `recall-internal.ts:1522`; reads
  `abstraction-nodes.ts` (340). Its own pipeline section (`harmonic-retrieval`), default off.
- `causal-trajectory.ts` (558) — `searchCausalTrajectories` at `recall-internal.ts:1282`; own section.
- `causal-chain.ts` used lazily: `await import("../causal-retrieval.js")` at `recall-internal.ts:1324`.

**Separate / experimental surfaces (NOT in `before_prompt_build`):**
- `graph-recall.ts` + `graph-retrieval.ts` — header says "ships disabled" until a bench
  justifies it (`graph-recall.ts:6-8`, :102). Only importer is `index.ts` (public re-export).
  `recallGraphEnabled` is read *only* inside `graph-recall.ts:113`.
- `deep-recall.ts` + ~25 `recall-deep-*.ts` modules — header: "the deep surface ONLY — never wired
  into `before_prompt_build` or any recall section" (`deep-recall.ts:5-7`).
- `tmt.ts` (486) — Temporal Memory Tree summaries; consumed by consolidation, surfaces as the
  `temporal-memory-tree` section, default off.
- `causal-retrieval.ts` (299), `causal-behavior.ts`, `causal-consolidation.ts`,
  `causal-trajectory-graph.ts` — no static importer from the recall path.

## 4. Token budgeting

Single enforcement point: `RecallSectionCoordinator` in
`orchestration/recall-section-coordinator.ts`.

- `getRecallBudgetChars(override)` — `:240`. Precedence: caller override -> `recallBudgetChars`
  -> `maxMemoryTokens * 4` (`:262`) -> `0`.
- `assembleRecallSections(sectionBuckets, budgetOverride)` — `:266`. Enforces **two** budgets in
  the same loop: `budget` (chars) and `tokenBudget = floor(maxMemoryTokens)` (`:327`), the latter
  measured with `estimateTokenCount` from `token-estimate.ts` (imported `:21`, used `:368, :388, :396, :468, :483`).
- `budget === 0` returns everything omitted, `truncated: true` (`:334-353`) — the documented
  zero-limit contract.
- Section order comes from `config.recallPipeline` (`:288-296`); unknown buckets are appended.
- Per-section caps: `getRecallSectionMaxChars(id)`; `memories` gets a reserved slot for the first
  atomic chunk so earlier sections cannot starve it (`:361-376`).
- Final clamp: `boundRecallContextComposition({context, footer, maxChars: recallBudgetChars})`
  at `recall-internal.ts:4960`.
- Config defaults: `maxMemoryTokens` 2000 (`config.ts:1596`); presets 1500 / 2000 / 3200 / 2400
  (`config.ts:594, 622, 644, 669`). Budget built by `buildRecallPipelineConfig` (`config.ts:4501`).

## 5. Config flags gating retrieval

Counting distinct `PluginConfig` keys in `types.ts` by prefix:
`recall*` 51, `qmd*` 43, `graph*` 54, `rerank*` 7 — and a prefix union including
`search*/lance*/orama*/meili*/remoteSearch*/trustScore*/memoryWorth*/conversationRecall*`
gives **~192 retrieval-adjacent config keys**. The default recall pipeline declares
**31 sections** (`config.ts:4242-4497`).

Load-bearing (everything else is a knob or an off-by-default tier):
- `searchBackend` (default `"qmd"`), `qmdEnabled` (default true, `config.ts:1598`),
  `qmdCollection`, `qmdMaxResults`, `qmdDaemonUrl`/`qmdDaemonEnabled`,
  `qmdSearchStrategy` (daemon plan, default `hybrid`), `qmdSubprocessStrategy` (default `query`).
- `maxMemoryTokens` / `recallBudgetChars` / `recallPipeline` / `recallResultLimit`.
- `recallMmrEnabled` — **default true** (`config.ts:3117`), `recallMmrTopN` 40, `recallMmrLambda` 0.7.
- `recallPlannerEnabled` — **default true** (`config.ts:3316`); `recallPlannerLlmEnabled` default false (:3322).
- `graphAssistInFullModeEnabled` — **default true** (`config.ts:3463`), `graphAssistMinSeedResults` (3).
- `rerankEnabled` — default **false** (`config.ts:1753`); `rerankProvider` `"local"|"cloud"`.
- `graphRecallEnabled` default false (:3402); `qmdColdTierEnabled` default false (:1612).
- Presets at `config.ts:594-683` flip `rerankEnabled` / `graphRecallEnabled` / `graphAssistInFullModeEnabled`.

## 6. Dead weight / compat / experimental candidates

- **Competing rerankers (5)**: `rerank.ts` (LLM local), `applyMemoryWorthRerank`,
  `applyTrustScoreRerank` (`recall-rerank-coordinator.ts`), QMD-internal rerank
  (`qmdQueryRerankEnabled`), `recall-mmr.ts`. Only MMR is on by default.
- **`rerankProvider: "cloud"`** — explicitly a no-op stub (`recall-internal.ts:3898`).
- **`direct-answer.ts` (515) + `direct-answer-wiring.ts`** — "pure decision layer" tier,
  `recallDirectAnswerEnabled` default off; 5 tuning keys.
- **`recall-xray.ts` (708) + `recall-xray-renderer.ts` + `recall-xray-cli.ts`** — pure
  observability; forces a capture queue and snapshot cloning into `orchestrator.ts:2359-2394`.
- **`recall-explain-renderer.ts`** — a *second*, legacy graph-path explain surface, distinct from xray.
- **`verified-recall.ts` (156) + `semantic-rule-verifier.ts`** — `verified-episodes`/`verified-rules` sections, both off by default.
- **`recall-qos.ts` (318)** — `yieldToEventLoop` + deadline plumbing that exists only because
  sections scan the whole corpus synchronously; unnecessary with few sections.
- **`harmonic-retrieval.ts` + `abstraction-nodes.ts` + `cue-anchors.ts` + `harmonic-construction*.ts`** — a parallel index, off by default.
- **`deep-recall.ts` + ~25 `recall-deep-*.ts`** — explicitly not on the hot path.
- **~24 `recall-navigate-*.ts`, ~22 `recall-state-view-*.ts`** — one-function-per-file surfaces.
- **`graph-recall.ts` / `graph-retrieval.ts` / `causal-retrieval.ts` / `causal-behavior.ts` /
  `causal-consolidation.ts` / `causal-trajectory-graph.ts`** — no static importer in the recall path.
- **Ecosystem-compat**: `access-mcp*.ts`/`access-http*.ts`/`access-cli.ts`, `citations.ts`
  (`<oai-mem-citation>`), `shim-openclaw-engram`, `engram.*`->`remnic.*` aliases, i18n
  (`cross-lingual-recall.ts`, `*-i18n.ts`, `orama-cjk-tokenizer.ts`), `retrieval-agents.ts` LLM fan-out.
- **Alternate backends** (`lancedb`, `meilisearch`, `orama`, `remote`) — ~70 KB of source plus
  ~40 config keys for paths that default off.
