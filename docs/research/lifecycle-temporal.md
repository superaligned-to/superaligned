# Nevermem grounding dossier — lifecycle & bi-temporal validity

All paths are relative to `/Users/rhighs/repos/remnic/packages/remnic-core/src/`.

**Headline: Graphiti-style bi-temporal validity ALREADY SHIPS.** `valid_at` /
`invalid_at` / `supersedes` / `supersededBy` exist on the record, half-open
`[valid_at, invalid_at)` semantics are centralized in one module, and an `as_of`
recall filter is wired HTTP → orchestrator → recall. Reuse target, not a rebuild.

## 1. Memory record shape — `types.ts:2802` `MemoryFrontmatter`

`export interface MemoryFrontmatter extends SourceConnectorProvenance, OriginMetadata, MemoryDriftProvenance`
Every temporal/lifecycle field, grouped by axis (`:N` = `types.ts` line):

- **Wall-clock/file times** — `created` :2815 (required; the `valid_at` fallback), `updated` :2816, `archivedAt` :2844, `forgottenAt` :2890, `forgottenReason` :2892.
- **Validity interval (Graphiti *valid-time*)** — **`valid_at?: string`** :2853 ("the moment at which the fact begins being true / authoritative", #680); **`invalid_at?: string`** :2862 (written by temporal-supersession = the superseder's `valid_at`); `expiresAt?` :2823 (TTL — "expires and gets cleaned up after this date"); `eventTimeSource?: "extracted"|"assumed"` :2882 (provenance of the interval).
- **Ingestion time (Graphiti *transaction-time*)** — **`observedAt?: string`** :2870, "when Remnic *learned* this fact. Distinct from `created` (file creation) and `valid_at` (event-time start)" (#1578). The second axis already exists.
- **Supersession graph** — `supersedes?` :2821, `supersededBy?` :2836, `supersededAt?` :2838, `supersessionCause?: "direct"|"dependency"` :2840, `invalidatedBy?` :2842, `lineage?: string[]` :2825, `links?: MemoryLink[]` :2934 (supports/contradicts/elaborates/causes), `derived_from?` :2970, `derived_via?` :2982.
- **Lifecycle/policy axes** — `status?: MemoryStatus` :2827, `lifecycleState?` :2894, `verificationState?` :2896, `policyClass?` :2898, `lastValidatedAt?` :2900, `decayScore?: number` :2902 [0,1], `heatScore?: number` :2904 [0,1].
- **Usage/value signals** — `accessCount?` :2907, `lastAccessed?` :2909, `mw_success?` :2919 / `mw_fail?` :2921 (Memory Worth, Beta(1,1) prior, #560), `importance?: ImportanceScore` :2924 (`{score, level, reasons, keywords}`, :2790), `reinforcement_count?` :2992, `last_reinforced_at?` :2999, `confidence`/`confidenceTier` :2817.
- **Blocking/integrity** — `blockedBy?` :2831 + `tombstoneBlockTier?: "exact"|"normalized"|"keyed"|"semantic"` :2833 (#1579), `contentHash?` :2960, `faithfulness?` :3032, `sources?` :3015 + `provenance?` :3022 (§6).
- **Structure** — `parentId`/`chunkIndex`/`chunkTotal` :2927-2931, `memoryKind?: "episode"|"note"|"box"|"dream"|"procedural"` :2946, `structuredAttributes?: Record<string,string>` :2948 (supersession key material).

## 2. `MemoryStatus` — canonical union at `types.ts:2768`

```ts
export type MemoryStatus =
  | "active" | "pending_review" | "rejected" | "quarantined"
  | "superseded" | "archived" | "forgotten";
```
Adjacent orthogonal axes, `types.ts:2784-2786`: `LifecycleState = candidate|validated|active|stale|archived`,
`VerificationState = unverified|user_confirmed|system_inferred|disputed`, `PolicyClass = ephemeral|durable|protected`.

"Is this current truth?" is **not one filter** — it is four, layered:
- `memory-lifecycle-ledger-utils.ts:110` — the nearest thing to canonical:
  `export function isActiveMemoryStatus(s) { return s === undefined || s === "active"; }`
  (~30 non-test import sites; `inferMemoryStatus` :98 derives status from `archivedAt`/path).
- `temporal-supersession.ts:1023` `shouldFilterSupersededFromRecall(fm, {enabled, includeInRecall})`
  — returns `fm.status === "superseded"`, with kill-switch + audit-mode escapes.
- `temporal-validity.ts:82` `isValidAsOf(fm, asOfMs)` — the interval gate.
- `contradiction/contradiction-scan.ts:40` has its **own** set:
  `export const ACTIVE_STATUSES: Set<MemoryStatus> = new Set(["active"])`.

Main read-path block: `orchestration/recall-internal.ts:4449-4465` — an inline
`memories.filter(...)` that hand-codes the precedence (active pass → superseded
deferred to `shouldFilterSupersededFromRecall` unless `as_of` is active →
everything else dropped). Second site at `recall-internal.ts:3284-3285`:
```ts
if (!memory || !isActiveMemoryStatus(memory.frontmatter.status)) continue;
if (!isValidAsOf(memory.frontmatter, asOfMs ?? Date.now())) continue;
```

## 3. temporal-* and lifecycle — what they actually do

- **`temporal-validity.ts` (8K, 4 exports)** — the bi-temporal core. `effectiveValidAt(fm)`
  (falls back to `created`), `effectiveInvalidAt(fm)` (falls back to `supersededAt` when
  `status === "superseded"`, for pre-#680 data — no backfill migration needed),
  `isValidAsOf(fm, asOfMs)`, `isValidityExpiredNow`. Header states the contract:
  *"Half-open interval semantics: `valid_at <= asOf < invalid_at`"* and *"when
  `invalid_at === asOf`, the fact is treated as NOT valid"*. `isValidAsOf` at :94
  fails **open** on non-finite `asOfMs` (`return true`) but conservatively closed on
  unparseable `valid_at`.
- **`temporal-supersession.ts` (1030 lines)** — the writer. `supersessionKeysForFact`
  (:114) derives keys from `entityRef` + `structuredAttributes`;
  `shouldSupersedeExisting` (:163) orders by effective validity;
  `applyTemporalSupersession` (:643) scans the corpus after a write, sets
  `status: superseded` + `supersededBy` + `invalid_at` (= successor's `valid_at`),
  expires child chunks (:453), and propagates one-hop dependency invalidation.
  **Auto**: called from 5 sites in `orchestration/extraction-persist.ts`
  (:518, :795, :920, :2353, :2640) — i.e. it fires on every extraction persist.
- **`temporal-index.ts` (1599 lines)** — *not* validity. A date/tag inverted index
  (`INDEX_VERSION = 2`, :95) over `state/`, per-memoryDir mutex (:249):
  `queryByDateRangeAsync` :1077, `queryTemporalTimelineAsync` :1114, `queryByTagsAsync` :1190,
  plus prompt heuristics (`isTemporalQuery` :1318, `recencyWindowBoundsFromPrompt` :1463).
- **`lifecycle.ts` (289 lines)** — a pure decay/heat policy engine, no I/O.
  `DEFAULT_POLICY` at :52 = `{promoteHeatThreshold: 0.55, staleDecayThreshold: 0.65,
  archiveDecayThreshold: 0.85, protectedCategories: ["decision","principle",
  "commitment","preference","procedure"]}`. `computeHeat` (:135), `computeDecay` (:172),
  `decideLifecycleTransition` (:209) → `{currentState, nextState, heatScore, decayScore,
  changed, reason}`; reasons include `archived_is_terminal`,
  `disputed_memories_do_not_promote_to_active`, `decay_exceeded_{archive,stale}_threshold`,
  `heat_exceeded_promote_threshold`. Driven by `orchestration/lifecycle-policy-coordinator.ts:398,:505`.
- **`lifecycle/`** — only `tombstones.ts` (46K): forget/block tiers (`exact`/`normalized`/`keyed`/`semantic`).

**Goal (a): the interval model exists. What's missing is uniformity — see §7.**

## 4. Contradiction / dedup / consolidation — auto vs on-demand

| module | trigger |
|---|---|
| `contradiction/contradiction-scan.ts:100` `runContradictionScan` | **Cron** (`engram-contradiction-scan`, `memory-governance-cron.ts:377`) **+ on-demand**: CLI `cli.ts:8577`, HTTP `POST /engram/v1/contradiction-scan` (`access-http.ts:2668`), op `contradiction_scan_run` (`access-operations-batch.ts:352`). Gated by `config.contradictionScan` (`contradiction-config.ts`, parsed `config.ts:1794`). |
| `contradiction/contradiction-judge.ts` (12K), `resolution.ts` (24K), `contradiction-review.ts` (22K) | LLM verdict + resolution + human review queue, inside the scan |
| `dedup/index.ts` (14.9K), `dedup/semantic.ts` (8.8K) | write-path semantic dedup |
| `dedup/merge-on-write.ts` | **default OFF** — header: *"Isolated merge-on-write judge (issue #2330 first slice). Default off. Persist wiring comes later."* `DEFAULT_MERGE_MIN = 0.8`, `DEFAULT_SKIP_THRESHOLD = 0.92`, `REFUSED_MERGE_CATEGORIES = ["procedure","reasoning_trace","moment","correction"]` |
| `dedup/novelty-gate.ts` | write-time novelty gate |
| `semantic-consolidation.ts` | `findSimilarClusters` (:61), `chooseConsolidationOperator` (:212) over `ConsolidationOperator` = split/merge/update (+`pattern-reinforcement`). Runs as the **REM** dreams phase (`types.ts:1474`) |
| `reconcile/` (`plan.ts` 34.8K, `manifest.ts`, `cursor.ts`) | cross-store reconciliation manifest/cursor — batch, on-demand |
| `orchestration/dependency-propagation.ts` | auto, one hop after supersession |

## 5. Dreams + maintenance crons — a retention/demote engine already exists

Six registered cron jobs, all in `maintenance/memory-governance-cron.ts:4-9`,
each created via `ensureCronJob` (:71, lock + atomic write) into OpenClaw's `jobs.json`:
`engram-day-summary` (:216, `expr: "47 23 * * *"`), `engram-nightly-governance` (:294),
`engram-procedural-mining` (:336), `engram-contradiction-scan` (:377),
`engram-pattern-reinforcement` (:424), `engram-graph-edge-decay` (:476, weekly Sun 04:13).
Registration is driven from `orchestration/maintenance.ts:265`.

**Dreams** (`maintenance/dreams-ledger.ts:23`): `type DreamsPhase = "lightSleep"|"rem"|"deepSleep"`
— :40-43 documents them as *"lightSleep — recent activity scoring + clustering; rem —
cross-session synthesis, supersession, consolidation; deepSleep — tier migration,
page-version snapshots, archive"*. Surfaced as `dreams_run` op /
`POST /engram/v1/dreams/run` (`access-http.ts:2917`) / `remnic dreams run` (`cli.ts:8614`),
with a durable ledger and `dryRun`. `surfaces/dreams.ts:255` is presentation only.

**Governance = the demote/prune policy engine** (`maintenance/memory-governance.ts`, 38K,
`RULE_VERSION = "memory-governance.v2"` :147). Two modes (`"shadow" | "apply"` :12).
Reason codes (:13): `exact_duplicate`, `semantic_duplicate_candidate`, `disputed_memory`,
`speculative_low_confidence`, `archive_candidate`, `explicit_capture_review`,
`malformed_import`. Actions (:33) are `"set_status" | "archive"` with
`suggestedStatus: pending_review | quarantined | rejected`. `buildProposedActions` :541,
`buildQualityScore` :619, `runMemoryGovernance` :810, plus a **reversible**
`MemoryGovernanceRestoreManifest` (:54) + `restoreMemoryGovernanceRun` (:1002). Invoked
auto from `orchestration/session-context.ts:367`, on-demand from `cli.ts:1090` /
`access-admin-ops-surface.ts:182`.

Hard delete is separate: `maintenance/purge.ts:127` `purgeMemories` (`PurgeTierFilter = "cold"|"all"`,
retention-window driven, #686), plus `forget.ts`, `graph-edge-decay.ts`, `pattern-reinforcement.ts` (17K).

## 6. Provenance

- `types.ts:3092` `ProvenanceSource { sessionKey; turnId?; observedAt; quote; charStart?; charEnd? }`
  (half-open span), attached via `sources?` + `provenance?: "verified"|"unverified"|"none"`.
- `source-attribution.ts` — `formatCitation` :117, `attachCitation` :455, `parseCitation` :475,
  `stripCitation` :552, template-safe variants :410/:608.
- `citations.ts` — `<oai-mem-citation>` blocks: `parseOaiMemCitation` :66,
  `formatOaiMemCitation` :178, `buildCitationGuidance` :206.
- `write-envelope.ts:143` — the sealed write contract:

```ts
export interface SealedMemoryEnvelope {
  readonly [sealed]: true;
  readonly content: string;              // caller bytes, verbatim
  readonly persistedBody: string;        // exact body persistence writes
  readonly sanitizeViolations: readonly string[];
  readonly salvageNotes: readonly string[];
  readonly category: MemoryCategory;
  readonly tags: readonly string[];
  readonly structuredAttributes: Readonly<Record<string,string>> | undefined;      // canonical
  readonly rawStructuredAttributes: Readonly<Record<string,string>> | undefined;   // byte-preserved
  readonly entityRef: string | undefined;
  readonly confidence: number | undefined;
  readonly ttl: string | undefined;
  readonly validAt: string | undefined;   // ← validity start already in the envelope
  readonly sourceConnector: string | undefined;
  readonly origin: string | undefined;
  readonly subject: MemorySubject | undefined;
  readonly sourceReason: string | undefined;
  readonly source: string;
  readonly composedAt: string;
}
```
`ComposeEnvelopeOptions { salvage?: boolean }` (:216) — strict for operator input,
salvage for machine input; `validAt` is **fatal in both modes**. Note the asymmetry:
the envelope carries `validAt` but **not** `invalidAt` — `invalid_at` is written only
by the supersession pipeline, never by a direct caller.

## 7. What would block adding `valid_from`/`valid_to` cleanly

The blocker is **not** the schema — it is that "current truth" is decided by hand-rolled
status comparisons scattered across the tree, each of which needs an interval check added.

- **157 non-test call sites across 63 files** (183 incl. tests) hand-code a literal
  status comparison — `status === "<one of the 7>"` or `status !== "active"`. Measured by
  `grep -rn` over `--include=*.ts packages/remnic-core/src` for those 8 literals, minus `*.test.ts`.
- **Three competing "active" definitions, already divergent**: `isActiveMemoryStatus`
  (`memory-lifecycle-ledger-utils.ts:110`, `undefined` IS active), `ACTIVE_STATUSES`
  (`contradiction/contradiction-scan.ts:40`, a `Set(["active"])` — `undefined` is NOT), and a bare
  `const ACTIVE_STATUS = "active"` (`orchestration/dependency-propagation.ts:80`).
- **Interval semantics are enforced at only 2 recall sites** (`recall-internal.ts:3285` and
  inside `boostSearchResults`) vs 157 status checks. New read surfaces silently get point-in-time.
- **Legacy compensation lives in the helper, not the data**: `effectiveInvalidAt`
  (`temporal-validity.ts:38-68`) reconstructs `invalid_at` from `supersededAt` under an
  explicit "BOUNDARY APPROXIMATION" comment. Renaming to `valid_from`/`valid_to` without
  carrying that fallback silently drops every pre-#680 superseded record from `as_of`.
- **Four orthogonal axes must be reconciled**, not one: `status`, `lifecycleState`,
  `verificationState`/`policyClass`, and the `[valid_at, invalid_at)` interval.
  `decideLifecycleTransition` (`lifecycle.ts:209`) ignores the interval entirely.
- **`invalid_at` has exactly one writer** (`applyTemporalSupersession`), reached only via
  `orchestration/extraction-persist.ts`; direct/API writes cannot set it. Making `valid_to`
  first-class means adding it to `SealedMemoryEnvelope` + `sealedWriteToLegacyArgs` + the
  fingerprint classification (`WRITE_FINGERPRINT_FIELDS` vs `FINGERPRINT_EXEMPT_FIELDS`).
- **The kill switch is status-shaped, not interval-shaped**:
  `temporalSupersessionEnabled` / `temporalSupersessionIncludeInRecall` gate a status
  string, so disabling supersession also disables the interval filter's main input.

**Mapping (extracted, not opinion):** `valid_from`→`valid_at`, `valid_to`→`invalid_at`,
`supersedes`→`supersedes`, `superseded_by`→`supersededBy`; `observedAt` supplies the
transaction-time axis. The port work is collapsing 157 status checks onto one predicate
that consults both status and interval.
