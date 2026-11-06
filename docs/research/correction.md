# Upstream correction subsystem — port dossier for Nevermem

Root: `/Users/rhighs/repos/remnic/packages/remnic-core/src/correction/`

## 1. Files (non-test; 9 files, 4,120 lines exactly)

| Lines | File | Responsibility |
|---|---|---|
| 1095 | correction-access-wiring.ts | Binds planner/executor deps to orchestrator+storage: search, target resolve, entity-neighbor expand, LLM classify prompt, diff render, write/retire/tombstone/audit/propagate |
| 762 | correction-executor.ts | The only writer. Applies a plan in non-destructive phase order; per-action results; partial outcomes |
| 699 | correction-planner.ts | Locate → classify → render diff → persist plan JSON. Plan store: load/list/markConsumed/reset/delete/stale-recovery |
| 481 | correction-contract.ts | Pure types + validators (request, 5 action kinds, memory draft, redaction-regex safety), deterministic fallback plan |
| 352 | passive-capture.ts | Routes detected corrections by mode off/queue/auto; auto-apply guards; dedup fingerprint; telemetry |
| 325 | passive-correction-detector.ts | Pure regex heuristic over user turns → `PassiveCorrection[]`. 13 patterns, 4 anti-fixture guards. **No LLM** |
| 216 | correction-service.ts | Namespace/ACL authorization façade; owns one planner + one executor; plan/apply/listPending/discard |
| 123 | passive-correction-notifications.ts | JSONL queue of auto-applied corrections, drained once by next briefing |
| 67  | index.ts | Barrel |

Tests add 3,933 more lines (8,053 total in dir).

## 2. Detection — three independent paths, none of them a field on the extraction schema

**Path A — heuristic, in-extraction (the one that matters).**
`detectPassiveCorrections(turns)` at `passive-correction-detector.ts:273`. Pure function, zero LLM. Scans
**user turns only**; 13 case-insensitive regexes, polarity `update`|`retract`|`stop_storing` (`:68-146`),
confidences 0.75–0.9. Four anti-fixture guards kill a whole turn — self-resolving, hypothetical, third-party,
tool-output (`:156-179`, applied `:247`) — plus a double-quote guard (`:225`) and `(turnIndex,targetHint)` dedup.
Chain: `extraction-run.ts:550` → `turn-ingestion.ts:806 maybeCapturePassiveCorrections` → `:822` detect → `:836` capture.
Runs **inside the same `runExtraction`**, after persistence, under the same abort signal and extraction deadline
(`extraction-run.ts:548-563` → `ExtractionDeadlineError("during_passive_capture")`). Fail-open: errors swallowed at `turn-ingestion.ts:876`.

**Path B — second LLM call, at plan time.** `classifyAndDraft` (`correction-access-wiring.ts:292`) sends
`CLASSIFY_SYSTEM_PROMPT` (`:977`) + candidate excerpts to `wiring.llmComplete`, gets back
`{classification, confidence, actions[], relevance[]}`. On any failure → `fallbackClassification` →
`deterministicFallbackPlan` (`correction-contract.ts:~440`): classification `outdated`, confidence 0, **empty actions**.
So an LLM outage yields a no-op plan, never a throw.

**Path C — explicit user surfaces.** `memory_correct_plan` / `memory_correct_apply` MCP tools,
`POST /engram/v1/correction/{plan,apply}` (`access-surface-catalog.ts:92,250`), CLI. Same service.

`correctionIntentModel` / `correctionIntentBaseUrl` are an **unwired pointer** — `faithfulness-config.ts:143-153`
says explicitly the rule-based detector remains the sole detector; consuming the model is out of scope.

## 3. What happens on detect — write order

`capturePassiveCorrections` (`passive-capture.ts:209`) per correction: dedup fingerprint → resolve `[m:xxxx]`
handles → `service.plan()` → mode `queue` stops here (plan pends on disk); mode `auto` runs
`evaluateAutoApplyGuards` (`:160` — live session, confidence ≥ floor, classification ∈ {outdated,wrong},
affected ≤ max, non-empty actions, kinds ⊆ {supersede,edit,retract}) → `service.apply(confirm:true)`.

Executor phases (`correction-executor.ts:200-640`):
0. `markConsumed(planId,"applying")` **before any mutation**; fail-closed if unwritable.
1. **New state first.** `writeReplacement` (`access-wiring.ts:400`) → `composeMemoryEnvelope({source:"correction"},{salvage:true})` → `storage.writeSealedMemory` with `supersedes: loserId`. If `tombstoneBlocked` the action **fails** rather than superseding with a non-active replacement (`:461`).
2. **Then destroy old.** `retireAndTombstone` (`:638`): `appendTombstone` FIRST, then `retireMemory`. `retireMemoryFn` (`access-wiring.ts:507`) writes frontmatter **directly**: `status:"superseded"|"forgotten"`, `supersededBy`, `supersededAt`, `invalid_at: validUntil` (only when `biTemporalEnabled`).
3. Propagation, best-effort: `indexPersistedMemory` per touched id.
4. **Audit record**: `appendAuditRecordFn` (`access-wiring.ts:738`) writes a `category:"correction"` memory (lands under `corrections/`), body from `buildAuditBody` — plan id, request text (redacted for never_store), classification, appliedAt, per-action status; tagged `correction-audit`, `plan:<id>`.
5. `markConsumed(status)`; a failure here is a warning, never a throw (a throw would make a client retry re-apply).

**It does NOT call `applyTemporalSupersession`.** That is a *separate, parallel* same-pass mechanism used by
normal extraction (`extraction-persist.ts:518, 795, 920, 2353, 2640`), keyed on `entityRef + structuredAttributes`
supersession keys. Two independent supersession routes coexist upstream.

## 4. Config keys (`config.ts:1818-1907`, `types.ts:906-948`)

| Key (nested / flat legacy) | Default | Effect |
|---|---|---|
| `correction.enabled` / `correctionEnabled` | `true` | Master gate (also via `resolveRecallAuxiliaryCapabilities().correction`) |
| `correction.applyRequiresConfirm` | `true` | Executor throws without `confirm:true` |
| `correction.maxAffected` | `10` | Plan bulk refusal (integer-validated) |
| `correction.planTtlHours` | `24` | Plan expiry; expired → discarded at apply |
| `correctionCapture.mode` | **`"off"`** | `off` \| `queue` \| `auto` — the same-pass switch |
| `correctionCapture.confidenceFloor` | `0.85` | Auto-apply gate |
| `correctionCapture.autoApplyMaxAffected` | `2` | Auto-apply gate |
| `correctionIntentModel` / `correctionIntentBaseUrl` | `""` | Unwired model-lab pointer |
| (`tombstones` gate) | on | `appendTombstone` returns null when off |

Note: same-pass auto-supersede is **off by default upstream**; the shipped bias is queue-for-review.

## 5. Minimum viable subset

**Core mechanism (KEEP) — ~540 ported lines:**

| Keep | From | Est. lines | Why |
|---|---|---|---|
| Detector, trimmed | passive-correction-detector.ts | 130 | Drop `stop_storing` polarity + handle extraction; keep 10 update/retract patterns + all 4 anti-fixture guards + quote guard. This is the whole "user said it's wrong" signal, free |
| Action types + validation | correction-contract.ts | 70 | Only `supersede` and `retract`. Drop `edit`, `rescope`, `redaction_rule` and the entire regex-safety block (~150 lines) |
| Target resolution + classify | access-wiring.ts (search/classify) | 90 | Search corpus for `targetHint`, cap at N, one classify call (or fold — see §6) |
| Executor core | correction-executor.ts | 180 | Phase 1 write replacement → phase 2 tombstone→retire → phase 4 audit. Keep the non-destructive ordering and the `tombstoneBlocked` refusal; drop the applying/partial state machine, cancellation choreography, `sanitizeErrorMessage` |
| Retire + audit writers | access-wiring.ts:507,738 | 60 | `status/supersededBy/supersededAt/invalid_at` frontmatter write; `category:"correction"` audit memory |
| Config + extraction wiring | config.ts, turn-ingestion.ts | 60 | 3 keys (`enabled`, `mode`, `confidenceFloor`); the ~40-line call in the extraction run |

**Surface (DROP) — ~3,580 lines:**
plan persistence to `state/corrections/pending/*.json`, plan IDs, TTL, `applying`/`partial`/`discarded` status
machine, `recoverStaleApplyingPlans`, `resetApplying`, `listPending`, `discard` (planner ~450 of 699) ·
review/queue mode + notifications JSONL (123) · `CorrectionService` namespace/ACL façade (216) ·
CLI/HTTP/MCP surfaces + output schemas + access-boundary entries · `edit` action + page-versioning +
undo/revert · `rescope` + destination authorization · `redaction_rule` + ReDoS validation ·
entity-graph 1-hop neighbor expansion · diff rendering · `[m:xxxx]` handle resolution ·
telemetry + suppression-reason counters · batch/bulk guards · confidence tiers beyond one floor.

**Design collapse that saves the most:** with no review queue the plan is an in-memory object, not a disk artifact. TTL, `assertSafePlanId`, atomic write, `parsePlan`, crash recovery, and the five-state lifecycle all exist *only* because upstream persists plans for a human to approve later.

**Cheaper alternative worth pricing first:** port `applyTemporalSupersession` (used at 5 sites in
`extraction-persist.ts`) instead. A correction that produces a new fact with the same
`entityRef + structuredAttributes` supersession key already supersedes the old one in-pass, with no
correction module at all. The correction module then only adds (a) an explicit recorded *reason*,
(b) retract-with-no-replacement, (c) coverage when supersession keys don't match. If (a) is the hard
requirement, a `correctionReason` field on the new memory's frontmatter is ~10 lines, not 540.

## 6. Separate LLM call vs. extraction schema field

**Fold it.** `ExtractedFactSchema` (`schemas.ts:54-144`) has no correction field today — no `supersedes`,
no `corrects`, nothing. Adding `corrections: [{targetHint, newAssertion, polarity}]` costs zero extra
round-trips, since extraction already makes one structured call over the same turns.

Upstream keeps them separate for a reason that **does not apply to Nevermem**: the correction surface is
*also* user-invoked (`remnic correct "..."`, MCP `memory_correct_plan`) with no extraction in flight, so it
needs a standalone classify call; passive capture just reuses it rather than forking a second classifier
(`passive-capture.ts:7`).

One real caveat: the extraction LLM does not see the stored corpus, whereas upstream's classify call is
handed located candidates (`buildClassifyPrompt`, `access-wiring.ts:996`). So folding needs the loser picked
without the LLM — resolve `targetHint` by search, then pick the loser by supersession key
(`entityRef + structuredAttributes`) exactly as `applyTemporalSupersession` does. That is deterministic,
free, and matches the mechanism upstream already trusts for in-pass supersession. Recommended:
**regex detector (free) → extraction-schema field for the corrected assertion (free) → key-based loser
resolution (free) → direct frontmatter write + audit memory.** Zero additional LLM calls for the whole feature.

## 7. `procedural/` deferral — genuinely additive, with one small pin

`procedural/` (14 files, 3,335 lines incl. tests; ~2,060 non-test) is almost entirely its own subsystem:
`procedure-miner.ts` runs on demand from `access-service.ts:122`; `procedure-recall.ts` builds an independent
`"procedure-recall"` section merged at `recall-internal.ts:2677-2687` behind `isRecallSectionEnabled`;
`library-maintenance.ts`, `skill-projection.ts`, `skill-io.ts`, `procedure-stats.ts` hang off CLI/connector
surfaces. None of that touches extraction. The **one** extraction-path coupling is small and worth pinning now:
`ExtractedFactSchema` carries a `procedureSteps` array and a `"procedure"` category, `extraction.ts:299` calls
`normalizeProcedureSteps`, and `extraction-injection-gate.ts:23` / `orchestrator.ts:59` call
`buildProcedurePersistBody` to render steps into the persisted body. Deferring is safe; to avoid a schema
migration later, reserve `category:"procedure"` in the enum and leave an optional `procedureSteps` field
unparsed — a two-line hedge. Miner, recall section, skills, and stats all bolt on after v1 with no rework.
