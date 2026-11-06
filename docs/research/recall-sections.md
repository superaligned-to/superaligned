# Nevermem dossier — recall sections, budgeting, graph decision

Companion to `retrieval.md`. Paths relative to `packages/remnic-core/src/`.

## 1. The 31 default sections (`config.ts:4239-4497`, `buildDefaultRecallPipeline`)

`cfg` is the **raw user config record** (presets merged at `config.ts:714`, before
`buildRecallPipelineConfig` at `:1483`). So these `=== true` / `!== false` expressions ARE
the shipped defaults, independent of `parseConfig` defaults.

| # | id | default | contributes |
|---|---|---|---|
| 1 | `shared-context` | OFF | cross-agent shared context blob; 4000 chars |
| 2 | `explicit-cue` | OFF | literal cue phrases ("remember when…") -> direct refs |
| 3 | `targeted-facts` | OFF | scan-window fact lookup for pointed questions |
| 4 | `focused-list` | OFF | list-shaped answers ("what are all my…") |
| 5 | `response-guidance` | OFF | learned style/response directives |
| 6 | `event-order` | OFF | chronological ordering of events in the window |
| 7 | `profile` | **ALWAYS** | `profile.md` prefs/patterns; own ratio cap |
| 8 | `identity-continuity` | OFF | identity reflections across sessions |
| 9 | `entity-retrieval` | **ON** (`!== false`) | entity cards + supporting facts + related entities; 2400 |
| 10 | `knowledge-index` | **ON** (`!== false`) | flat list of ≤40 known entity names; 4000 |
| 11 | `verbatim-artifacts` | OFF | the ONLY legal path for `artifacts/` content |
| 12 | `procedure-recall` | **ON** (`procedural.enabled` defaults true) | procedural/how-to memories; 2400 |
| 13 | `memory-boxes` | OFF | v8.0 Memory Box + Trace Weaver bundles |
| 14 | `temporal-memory-tree` | OFF | `tmt.ts` hierarchical time summaries |
| 15 | `lcm-compressed-history` | OFF | LCM-compressed conversation history |
| 16 | `objective-state` | OFF | current goals/objectives state; 1800 |
| 17 | `causal-trajectories` | OFF | `causal-trajectory.ts` cause->effect chains; 2200 |
| 18 | `trust-zones` | OFF | trust-scoped memory zones; 1800 |
| 19 | `harmonic-retrieval` | OFF | abstraction-node parallel index; 2200 |
| 20 | `verified-episodes` | OFF | `verified-recall.ts` episodes; 1800 |
| 21 | `verified-rules` | OFF | `semantic-rule-verifier.ts` rules; 1800 |
| 22 | `work-products` | OFF | `work/` docs and plans; 1800 |
| 23 | `memories` | **ALWAYS** | THE search-results section; atomic per-memory chunks; NO maxChars |
| 24 | `episodic-context` | OFF | surrounding turns of a matched episode; 2400 |
| 25 | `compression-guidelines` | OFF | learned compression rubrics |
| 26 | `native-knowledge` | OFF | curated docs corpus; 2400 |
| 27 | `transcript` | **ON** (`!== false`) | last 50 turns, 12h lookback, 1000 tok |
| 28 | `summaries` | **ON** (`hourlySummariesEnabled !== false`) | ≤6 hourly summaries, 24h |
| 29 | `conversation-recall` | OFF | FAISS conversation index top-3; 2500 |
| 30 | `compounding` | OFF | mined patterns + rubrics |
| 31 | `questions` | OFF | curiosity questions (`injectQuestions`) |

## 2. Grouping

- **ALWAYS-ON (2)** — unconditional `enabled: true`: `profile`, `memories`. Only these two are hard-coded; all 29 others are config expressions.
- **DEFAULT-ON-BUT-CONDITIONAL (5)**: `entity-retrieval`, `knowledge-index`, `procedure-recall`, `transcript`, `summaries`. Enabled, but emit nothing unless their data exists (no entity files, no transcript in the 12h window, no procedural memories).
- **DEFAULT-OFF (24)**. Several need an optional subsystem, not just a flag: `conversation-recall` (FAISS index), `harmonic-retrieval` (abstraction-node index), `native-knowledge` (curated corpus), `lcm-compressed-history` (LCM compressor), `causal-trajectories` (causal edges — see §4).

**A stock request populates at most 7 sections, typically 3-4** (`profile`, `memories`, `transcript`, plus `entity-retrieval` when entity files exist). 24 are dark code.

**Recommended fixed 6:** `profile`, `memories`, `entity-retrieval`, `transcript`, `summaries`, `procedure-recall`. Drop `knowledge-index` — a bare list of ≤40 entity names costing up to 4000 chars (the largest cap in the table), strictly weaker than `entity-retrieval`, which returns the same entities with content. If procedural memory is out of v1 scope, promote `knowledge-index` back or leave slot 6 empty.

## 3. Per-section budgeting (`orchestration/recall-section-coordinator.ts`)

Two budgets, one loop (`assembleRecallSections`, `:266`): `budget` chars = `getRecallBudgetChars(override)` (`:240`) = override -> `recallBudgetChars` -> `maxMemoryTokens * 4` -> `0`; and `tokenBudget = max(0, floor(maxMemoryTokens))` (`:327`) via script-aware `estimateTokenCount`. `budget === 0` returns all-omitted, `truncated: true` (`:334-353`) — the zero-limit contract.

**`getRecallSectionMaxChars(id)` (`:107`) is a pure config lookup — it does NOT divide the budget.** It reads the pipeline entry's own `maxChars` literal: `undefined` when no entry or non-numeric, `null` when explicitly null (no cap), else `max(0, floor(v))`. The literals are those in §1. `memories` declares none -> `undefined` -> uncapped per-section, bounded only by the running global budget.

Order = `config.recallPipeline` order filtered by `entry.enabled !== false && resolveSectionEnabled(id, true)` (`:288-296`); buckets absent from the pipeline are appended after (`:305-322`). Empty buckets are skipped entirely — an enabled-but-empty section costs nothing, not even a separator. Per-iteration allocation (`:377-410`):

```
separatorChars  = selected.size > 0 ? 7 : 0             // "\n\n---\n\n"
available       = budget - usedChars - separatorChars
availableTokens = tokenBudget - usedTokens - estTok(sep)
memoryReserve   = reservedMemory ? reservedMemory.chars + 7 : 0
allocatedChars  = min(available - memoryReserve, sectionMaxChars ?? Infinity)
allocatedTokens = availableTokens - (reservedMemory ? reservedMemory.tokens + estTok(sep) : 0)
if (allocatedChars <= 0 || allocatedTokens <= 0) { truncated = true; continue }
```

**Reserved slot for `memories` (`:355-376`)** — the anti-starvation rule. (1) `memoryBudget = getRecallSectionMaxChars("memories") ?? budget` (in practice `budget`); `memoryAllocationBudget = min(budget, memoryBudget)`. (2) Walk `memories`' chunks in order; take the FIRST that is `atomic`, has `content.length <= memoryAllocationBudget` AND `estimateTokenCount <= tokenBudget`; record `firstAtomicMemoryReserve = {chars, tokens}`; break. (3) Apply the reserve **only to sections positioned BEFORE `memories`** in `allocationOrder` (`memoryIndex > allocationOrder.indexOf(id)`, `:391-393`) — they must leave `reserve.chars + 7` chars and `reserve.tokens + estTok(sep)` tokens; sections after see no reserve. (4) Net: **at least one whole memory always survives**, however fat `profile` or `entity-retrieval` are. If no atomic chunk fits at all the reserve is `undefined` and earlier sections get the full remainder.

Two rendering modes. Non-`memories`, or `memories` with zero atomic chunks (`:419-450`): join chunks with `\n\n`, then `truncateRecallSectionToBudget` — grapheme-safe char truncation, then a **binary search over grapheme units** for the token bound, appending `\n\n...(trimmed)\n` when it fits (`:180-235`). `profile` gets a pre-clamp: `min(floor(budget * (recallProfileMaxRatio ?? 0.3)), maxChars("profile") ?? budget)` then `truncateProfileToBoundary` (line-aware, never mid-bullet) (`:422-439`). `memories` with atomic chunks (`:451-540`): **never truncates a memory.** Greedily appends whole chunks while both bounds hold; on overflow sets `truncated = true` and continues (a later, smaller chunk may still fit). If a leading non-atomic preamble was included but no atomic chunk fits alongside it, the preamble is DROPPED so the first memory takes its place (`:485-503`). Included chunks push `{id, path, namespace}` onto `includedMemories` for the citation trail. Final global clamp is external: `boundRecallContextComposition` at `recall-internal.ts:4960`.

**Reimplementing with 6:** nothing here is 31-specific. Keep the two-budget loop, separator accounting, literal per-section `maxChars`, the first-atomic reserve applied only to earlier sections, never-truncate-a-memory, and `budget === 0` -> all-omitted. Drop the binary-search token truncation only if char-only bounds are acceptable (Latin-only).

## 4. GRAPH DECISION

**Who writes edges, when.** Coupled to the extraction persist path as a fail-open tail call: `orchestration/extraction-persist.ts:2487`/`:2748` -> `deps.buildGraphEdge` -> `orchestration/persistence-index.ts:352` -> `GraphIndex.onMemoryWritten` (`graph.ts:578`) -> `appendEdge` (`graph.ts:146`, JSONL append under a per-file write lock). Three edge kinds, all derived from data already on disk after the write: **entity** = `frontmatter.entityRef` -> other memories with the same `entityRef` (`persistence-index.ts:365-378`, capped by `maxEntityGraphEdgesPerMemory`); **time** = `threadId` -> most recent memory in that thread (`resolveRecentThreadMemoryPaths`, maxRecent 3); **causal** = literal match against `CAUSAL_PHRASES = ["as a result","led to","because of","therefore","caused","because"]` (`graph.ts:99`). A separate cron, `maintenance/graph-edge-decay.ts`, atomically rewrites each JSONL to decay `confidence`.

**Critical default:** `multiGraphMemoryEnabled: cfg.multiGraphMemoryEnabled === true` (`config.ts:3401`) — **FALSE**. `onMemoryWritten` returns immediately when off (`graph.ts:600`) and `spreadingActivation` returns `[]` (`graph.ts:833`). Only the comprehensive-tier preset (`config.ts:654`) enables it. **Stock upstream ships with all three graphs permanently empty and expansion inert**, despite `graphAssistInFullModeEnabled` defaulting true (`config.ts:3463`).

**Query-time expansion.** Gate at `recall-internal.ts:3704-3711`: `graphCaps.multiGraphMemory && graphAssistInFullMode && recallMode === "full" && memoryResults.length >= graphAssistMinSeedResults(3)`, or `recallMode === "graph_mode"`. Then `expandResultsViaGraph` (`graph-recall-coordinator.ts:196`): bucket seeds by namespace, resolving ambiguous ownership against per-namespace storage (may hit disk per seed) -> `spreadingActivation` (`graph.ts:800`), BFS with `graphActivationDecay` per hop, edges below `graphTraversalConfidenceFloor` pruned at index time, optional PageRank refinement + lateral inhibition (`graph.ts:1082`/`:1170`) -> load each candidate's `MemoryFile` to check `isValidAsOf`/`isValidityExpiredNow`/lifecycle status (one file read per candidate, via `GraphPathStateLoader`) -> `blendGraphExpandedRecallScore` + `mergeGraphExpandedResults` (dedupe by `namespace\0path`, best score wins) -> `recordLastGraphRecallSnapshot` writes a JSON snapshot to disk.

**IO shape: reads the whole JSONL, but only on cache miss.** `loadEdgesCached` (`graph.ts:449`) is an instance-level cache, 5-minute TTL (`EDGE_CACHE_TTL_MS = 300_000`). The comment at `graph.ts:418` states the uncached cost: **30k+ entity edges = ~6 MB JSONL = 2-4 s per read+parse.** Writes no longer null the cache (#1904); they push in place, but only after stat-verifying size+mtime+inode per file to prove no peer process wrote — any divergence forces a full reload. Adjacency is rebuilt from scratch every call (`graph.ts:855-871`, O(E), deadline-checked every 1024 edges). Steady state: O(E) adjacency + O(candidates) file reads, with a 2-4 s cliff every 5 min or on any cross-process write.

### Verdict: DEFER TO v2. Do NOT write edges in v1.

**The seam is narrow.** Expansion enters at exactly one point — `recall-internal.ts:3710` — strictly between seed merge and policy filtering, and is a pure function `(seedResults, namespaces, limit) -> merged QmdSearchResult[]`. `mergeGraphExpandedResults` already dedupes, so with expansion off the merge is `merge(seeds, [])` and every downstream stage (filter, boost, MMR, cap, format) is untouched. Adding it later is a one-call insertion.

**The graph does not need to exist from day one — this is the decisive point.** Every input to `onMemoryWritten` is recoverable from the persisted memory files: `entityRef` and `threadId` are frontmatter fields, entity siblings are an `entityRef` equality scan, thread recency is a sort of that thread's memories by `created`, and the causal edge is a literal phrase match on `content`. **No transient extraction-time state is involved.** A v2 backfill is one pass over `memoryDir` calling the same `onMemoryWritten` per file in `created` order — identical code path, replayed. The only unrecoverable value is edge `ts` (append wall-clock, consumed by decay), and synthesizing it from `frontmatter.created` is strictly more correct. Upstream's own defaults corroborate this: the shipped product already runs indefinitely with zero edges and backfills only when an operator opts into the comprehensive preset. Carrying edge-writing in v1 buys a 1,192-line module, a JSONL write lock, a decay cron, a stat-based cache-coherence protocol, and a 2-4 s cold-read cliff — for nothing until expansion exists.

**v1 cost to keep the door open — exactly this and no more:** always write `entityRef`, `threadId`, and `created` to memory frontmatter. That is the whole prerequisite for a clean v2 backfill.

## 5. Is `entity-retrieval.ts` separable from graph expansion? YES — completely.

No import of `graph.ts`, no reference to `GraphIndex`, `readEdges`, or `spreadingActivation` (verified against its full import block, `:1-24`). It reads entity markdown via `StorageManager`, matches entity names against the prompt and the last `entityRetrievalRecentTurns` (6) transcript turns, and renders cards. Its "related entities" — the surface most resembling graph expansion — comes from `candidate.entry.relationships.slice(0, maxRelatedEntities)` (`:1016`), parsed from the entity file's own structured sections (`entity-schema.ts`), NOT from the JSONL edge store. Supporting facts are a scan of memories whose `frontmatter.entityRef` matches. It keeps its own `EntityMentionIndex` under `state/` (`readEntityIndexState`, `:333`). The two only overlap conceptually — both join on `entityRef`, and `buildGraphEdge` runs the same equality scan inline (`persistence-index.ts:365-378`). Shipping `entity-retrieval` in v1 with no graph loses nothing, which is why it earns a slot in the fixed 6 while graph expansion does not.
