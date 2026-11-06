# Nevermem port viability — 17 candidate modules

Measured against `packages/remnic-core/src` @ `main` (b13c651b5). "Runtime closure" =
transitive fixpoint over non-type-only relative imports (type-only edges erased, as `tsc`
does). Line counts are physical lines / (non-blank, non-comment) code lines.

## Table

| # | Module | lines (code) | Runtime imports (must port) | Type-only imports (free) | Runtime closure | Verdict |
|---|---|---|---|---|---|---|
| 1 | `temporal-validity.ts` | 180 (75) | — | `types.js` | 0 mods / 0 ln | **CLEAN** |
| 2 | `write-envelope.ts` | 932 (574) | `memory-subject`, `recall-tag-filter`, `utils/iso-timestamp`, `structured-attributes` | `types.js` | 13 mods / 3,728 ln | **SHALLOW\*** |
| 3 | `buffer.ts` | 1130 (755) | `logger`, `abort-error`, `signal`, `capabilities`, `namespaces/principal`, `orchestration/extraction-run`, `buffer-turn-helpers` | `storage.js`, `types.js`, `extraction-liveness` | 147 mods / 59,332 ln | **ENTANGLED\*** |
| 4 | `signal.ts` | 91 (78) | — | `types.js` | 0 mods / 0 ln | **CLEAN** |
| 5 | `importance.ts` | 338 (213) | `utils/script-aware-text` (53 ln) | `types.js` | 1 mod / 53 ln | **CLEAN** |
| 6 | `graph.ts` | 1192 (798) | `graph-edge-reinforcement`, `graph-events`, `graph-path-reconstruction` + node builtins; dyn `import("./logger.js")` ×2 | `capabilities.js` | 3 mods / 439 ln | **SHALLOW** |
| 7 | `recall-mmr.ts` | 607 (356) | — (**zero import statements of any kind**) | — | 0 mods / 0 ln | **CLEAN** |
| 8 | `orchestration/recall-section-coordinator.ts` | 645 (581) | `token-estimate`, `whitespace` | `recall-state`, `types.js` | 2 mods / 153 ln | **CLEAN** |
| 9 | `scopes/scope-plan.ts` | 601 (310) | `capabilities`, `namespaces/principal`, `namespaces/identity`, `access-token-capabilities`, `namespaces/scope-profiles`, `coding/coding-namespace` | `namespaces/scope-profiles` (type), `types.js` | 13 mods / 3,804 ln | **ENTANGLED (moderate)** |
| 10 | `namespaces/principal.ts` | 160 (114) | `capabilities`, `routing/engine`, `namespaces/identity` | `types.js` | 3 mods / 1,498 ln | **SHALLOW\*** |
| 11 | `access-token-capabilities.ts` | 429 (217) | `access-errors` (24 ln) | — | 1 mod / 24 ln | **CLEAN** |
| 12 | `tokens.ts` | 327 (244) | `runtime/env`, `access-token-capabilities`, `access-errors` | — | 3 mods / 499 ln | **SHALLOW** |
| 13 | `cli-fallback.ts` | 162 (139) | — | `types.js` | 0 mods / 0 ln | **CLEAN** |
| 14 | `lifecycle.ts` | 289 (244) | — | `types.js` | 0 mods / 0 ln | **CLEAN** |
| 15 | `orchestration/graph-recall-coordinator.ts` | 661 (605) | `recall-state`, `graph-path-scoring`, `temporal-validity`, `memory-lifecycle-ledger-utils`, `graph-path-state-loader`, `qmd-result-resolver`, `logger` | `types.js`, `index.js`(StorageManager), `graph.js`, `recall-state`(GraphRecallExpandedEntry) | 48 mods / 15,272 ln | **ENTANGLED\*** |
| 16 | `storage-contract/harness.ts` | 148 (100) | `storage` (**concrete class**), `namespaces/storage` (**concrete class**) | `types.js` | 127 mods / 51,723 ln | **ENTANGLED** |
| 17 | `testing/lifecycle-matrix.ts` | 281 (192) | — (`createRequire("node:test")` only) | — | 0 mods / 0 ln | **CLEAN** |

`*` = the closure is dominated by one or two *severable* edges; see below.

## Severable seams (this is where the cost estimate actually moves)

Four of the five bad numbers are artifacts of a single tiny symbol reaching into a huge file.
Extracting the symbol collapses the closure — no rewrite required.

- **`buffer.ts` — 59,332 → ~1,700 lines.** The entire 145-module tail hangs off
  `import { ExtractionDeadlineError } from "./orchestration/extraction-run.js"` (buffer.ts:15),
  used at exactly one site (buffer.ts:956). `ExtractionDeadlineError` is a **7-line `Error`
  subclass** (extraction-run.ts:56-63). Copy it into Nevermem and `buffer.ts` becomes
  SHALLOW: `logger`(103) + `abort-error`(64) + `signal`(92) + `buffer-turn-helpers`(169) +
  `capabilities`(1,292) + `namespaces/principal`(4 mods/1,659). `StorageManager` and
  `ExtractionBufferSnapshot` are already type-only.
- **`namespaces/principal.ts` / `scopes/scope-plan.ts` — `capabilities.ts` (1,292 ln) is
  imported for `resolveNamespaceCapabilities`, a 6-line function returning
  `Object.freeze({ namespaces: config.namespacesEnabled })` (capabilities.ts:456-461).**
  `routing/engine.ts` (171 ln) is imported only for `isLikelyUnsafeRegex`. Both are
  copy-a-function seams. Post-extraction `principal.ts` is CLEAN-ish (~33 ln of
  `namespaces/identity` plus two copied functions).
- **`orchestration/graph-recall-coordinator.ts` — 15,272 → ~3,300 lines.** 12,505 of those
  lines are the `qmd-result-resolver` closure, pulled for `qmdCollectionPathParts` (~30 ln,
  qmd-result-resolver.ts:68-95, depends only on `normalizeQmdResultPath`). The other real
  cost is `recall-state.ts` (7 mods / 2,232 ln) for `clampGraphRecallExpandedEntries` — also
  a leaf-ish validator, but `recall-state.ts` itself pulls atomic-file/file-lock/path-containment
  utils. Extract both symbols → SHALLOW. `StorageManager` and `GraphIndex` are type-only here.
- **`write-envelope.ts` — 3,728 → ~500 lines.** `memory-subject.ts` (3,316-line closure,
  via `ContentHashIndex` + `sanitize`) is imported for `isMemorySubject`, a **3-line literal
  check** (memory-subject.ts:32-34). Copy it and the remaining runtime deps are
  `recall-tag-filter`(144) + `utils/iso-timestamp`(165) + `structured-attributes`(168).

Genuinely entangled after seam analysis: **`scopes/scope-plan.ts`** (`scope-profiles` 11 mods /
3,350 ln and `coding/coding-namespace` 6 mods / 1,211 ln are real multi-symbol dependencies,
not one-liners) and **`storage-contract/harness.ts`** (see below).

## The `types.ts` question — answer: all type-only, plan holds, but PluginConfig is the catch

**Every** import of `types.js` across all 17 modules is a syntactic `import type { … }`. Verified
line-by-line: temporal-validity:27, write-envelope:28, buffer:12, signal:1, importance:9,
recall-section-coordinator:23, scope-plan:66, principal:2, cli-fallback:1, lifecycle:7,
graph-recall-coordinator:25, harness:24. (graph.ts, recall-mmr.ts, access-token-capabilities.ts,
tokens.ts, lifecycle-matrix.ts don't touch types.ts at all.) **Zero runtime imports from
types.ts.** For completeness, types.ts *does* export 5 runtime values —
`RECALL_DISCLOSURE_LEVELS`, `DEFAULT_RECALL_DISCLOSURE`, `isRecallDisclosure`,
`confidenceTier`, `SPECULATIVE_TTL_DAYS` — but **none of these 17 modules import any of
them**, so nothing runtime has to be carried on their account.

Distinct type names pulled: **21** — `MemoryFrontmatter`, `MemoryCategory`, `MemorySubject`,
`BufferEntryState`, `BufferState`, `BufferSurpriseEvent`, `BufferTurn`, `PluginConfig`,
`SignalLevel`, `SignalScanResult`, `ImportanceLevel`, `ImportanceScore`, `MemoryFile`,
`RecallSectionConfig`, `CodingContext`, `CodexCliReasoningEffort`, `LifecycleState`,
`VerificationState`, `MemoryIntent`, `QmdSearchResult`, `RecallPlanMode`.

**Caveat that the plan must absorb:** 21 seed names are not 21 declarations. Their transitive
type closure inside types.ts is **105 of 184 exported declarations, ≈2,716 of 3,886 lines (70%)**.
The driver is `PluginConfig`, a **single 1,653-line interface** (43% of the file) that every
subsystem's config block hangs off. So "define a much smaller types.ts" is true only if
Nevermem also **shrinks `PluginConfig` to the config keys it actually reads** — mechanical
pruning of types.ts by import-graph alone buys ~30%. Prune `PluginConfig` first and the
remaining 20 seeds close over roughly 1,000 lines. This is a design task, not a copy task,
and it is the one place the "port verbatim" framing understates effort.

## The harness question — answer: concrete class, not a port. Adapting is required.

`storage-contract/harness.ts` binds to the **concrete `StorageManager` class** and the
concrete `NamespaceStorageRouter` class. There is no `StorageManager` interface or port
anywhere in `remnic-core` (`grep -E '^export (interface|type) Storage'` finds only unrelated
`MemoryStoreRequest`/`MemoryStoreOutput` access-schema types). Specifically the harness:

- calls the **static** `StorageManager.clearAllStaticCaches()` (harness.ts:28) — a static
  method has no interface expression, so no port can express this contract;
- does `new StorageManager(baseDir)` (harness.ts:47) — direct constructor coupling;
- calls instance methods `ensureDirectories()` and `invalidateAllMemoriesCacheForDir()`;
- does `new NamespaceStorageRouter(config)` with a `PluginConfig` cast.

`../storage.js` alone is a **125-module / 50,916-line** closure (`storage.ts` is 7,315 lines);
adding `namespaces/storage.js` takes it to 127 / 51,723. Of the 9 sibling suites, **8 import
`../storage.js` or `../namespaces/storage.js` directly** (only `atomicity.test.ts` avoids it,
testing `secure-store/secure-fs` instead), and 7 of them reference `StorageManager` by name —
`cache-coherence.test.ts` does so 40 times, `surface.test.ts` 8 times. `surface.test.ts` is
explicitly a *public-surface* assertion over the class shape. `round-trip.test.ts` additionally
pulls `../types.js` at **runtime** (not `import type`) and `../utils/category-dir.js`.

**Consequence for the plan: a fresh Nevermem storage implementation cannot be validated
against this suite as-is.** The seam to build is a two-part adaptation:

1. Introduce a `StorageLike` interface capturing the instance methods the 9 suites exercise,
   plus a `StorageFactory` value (`{ create(baseDir), clearAllStaticCaches() }`) to carry the
   static half that an interface cannot. Rewrite `harness.ts` to take that factory — that is
   the only file that needs to change if the suites are otherwise left alone.
2. The suites themselves still need edits wherever they name `StorageManager` directly
   (~60 references, concentrated in `cache-coherence.test.ts` and `surface.test.ts`) and
   wherever they assert on cache internals (`invalidateAllMemoriesCacheForDir`, version
   sentinels, secure-store entity cache) that are `StorageManager` implementation details
   rather than storage-contract behavior. Budget `surface.test.ts` and `cache-coherence.test.ts`
   as **rewrite**, not port; the other 7 are mostly mechanical rename + factory injection.

Treat "port the storage-contract suite" as ~1–2 days of adaptation, not a copy, and do not
count `harness.ts` (148 lines) as a 148-line item.
