import { infiniteQueryOptions } from "@tanstack/react-query";
import { Schema } from "effect";
import { path } from "../../api/path.ts";
import { readOptions } from "../../api/read-options.ts";
import type { Request } from "../../api/request.ts";
import { runQuery } from "../../api/run-query.ts";

const Num = Schema.Number;

const Opt = <A, I>(schema: Schema.Schema<A, I>) => Schema.optionalWith(schema, { exact: true });

const Tally = Schema.Record({ key: Schema.String, value: Num });

export const IngestHealth = Schema.Struct({
  observations: Num,
  bufferVerdicts: Tally,
  extractions: Num,
  factsProduced: Num,
  stageErrors: Num,
  written: Num,
  rejected: Tally,
  lastWriteAt: Schema.NullOr(Schema.String),
  yieldPct: Num,
  duplicateShare: Num,
  droppedAppends: Num,
  writtenPerDay: Schema.Array(Schema.Struct({ day: Schema.String, written: Num })),
  observedPerDay: Schema.Array(Schema.Struct({ day: Schema.String, observed: Num })),
});

export type IngestHealth = typeof IngestHealth.Type;

export const JournalEntry = Schema.Struct({
  at: Schema.String,
  sessionKey: Schema.String,
  observationId: Schema.String,
  stage: Schema.String,
  role: Opt(Schema.String),
  verdict: Opt(Schema.String),
  facts: Opt(Num),
  latencyMs: Opt(Num),
  error: Opt(Schema.String),
  detail: Opt(Schema.String),
  text: Opt(Schema.String),
  memoryId: Opt(Schema.String),
});

export type JournalEntry = typeof JournalEntry.Type;

export const JournalPage = Schema.Struct({
  entries: Schema.Array(JournalEntry),
  nextCursor: Schema.NullOr(Schema.String),
  total: Num,
});

export const JanitorRunEntry = Schema.Struct({
  at: Schema.String,
  runId: Schema.String,
  trigger: Schema.String,
  applied: Schema.Boolean,
  duplicates: Num,
  contradictions: Num,
  entityMerges: Num,
  derivations: Num,
  governanceActions: Num,
  jobsDone: Opt(Num),
  jobsLeft: Opt(Num),
  stoppedAtBudget: Opt(Schema.Boolean),
});

export type JanitorRunEntry = typeof JanitorRunEntry.Type;

export const JanitorRun = Schema.Struct({
  entry: JanitorRunEntry,
  proposal: Opt(
    Schema.Struct({
      mode: Schema.String,
      actions: Schema.Array(
        Schema.Struct({
          id: Schema.String,
          kind: Schema.String,
          reason: Schema.String,
          detail: Schema.String,
          memberIds: Schema.Array(Schema.String),
          applied: Schema.Boolean,
          reversible: Schema.Boolean,
        }),
      ),
    }),
  ),
});

export type JanitorRun = typeof JanitorRun.Type;

export const Changes = Schema.Struct({
  total: Num,
  totals: Tally,
  changes: Schema.Array(
    Schema.Struct({ kind: Schema.String, label: Schema.String, id: Schema.String, at: Schema.String }),
  ),
});

export type Changes = typeof Changes.Type;

export const RuleProposals = Schema.Struct({
  total: Num,
  proposals: Schema.Array(
    Schema.Struct({
      id: Schema.String,
      at: Schema.String,
      occurrenceCount: Num,
      state: Schema.String,
      targetHint: Opt(Schema.String),
      suggestedRule: Opt(Schema.String),
    }),
  ),
});

export type RuleProposals = typeof RuleProposals.Type;

export const HEALTH_WINDOWS = [
  { value: "24", label: "Last 24 hours" },
  { value: "72", label: "Last 3 days" },
  { value: "168", label: "Last 7 days" },
] as const;

export type HealthWindow = (typeof HEALTH_WINDOWS)[number]["value"];

export const STAGES = [
  { value: "all", label: "All stages" },
  { value: "observed", label: "Observed" },
  { value: "buffer", label: "Buffer" },
  { value: "extraction", label: "Extraction" },
  { value: "persist", label: "Persist" },
] as const;

export type Stage = (typeof STAGES)[number]["value"];

export const VERDICTS = [
  { value: "all", label: "Any outcome" },
  ...[
    "written",
    "duplicate",
    "judge",
    "importance",
    "never_store",
    "credential",
    "kept_by_operator",
    "queued",
    "held",
    "deduped",
    "below_min_chars",
    "empty",
  ].map((v) => ({ value: v, label: v.replaceAll("_", " ") })),
] as const;

const chosen = (value: string): string | undefined => (value === "all" ? undefined : value);

export const ingestionQueries = (request: Request, namespace: string | undefined) => ({
  health: (hours: HealthWindow) =>
    readOptions(["ingest-health", namespace, hours], () =>
      request(IngestHealth, path("/v1/ingest-health", { namespace, windowHours: hours })),
    ),
  runs: readOptions(["janitor-runs", namespace], () =>
    request(Schema.Array(JanitorRunEntry), path("/v1/janitor/runs", { namespace, limit: 10 })),
  ),
  run: (runId: string) =>
    readOptions(["janitor-run", runId], () => request(JanitorRun, path("/v1/janitor/run", { runId }))),
  changes: readOptions(["changes", namespace], () => request(Changes, path("/v1/changes", { namespace, limit: 12 }))),
  proposals: readOptions(["rule-proposals", namespace], () =>
    request(RuleProposals, path("/v1/rule-proposals", { namespace })),
  ),
  journal: (stage: string, verdict: string) =>
    infiniteQueryOptions({
      queryKey: ["ingest-journal", namespace, stage, verdict],
      initialPageParam: "",
      queryFn: ({ pageParam, signal }) =>
        runQuery(
          request(
            JournalPage,
            path("/v1/ingest-journal", {
              namespace,
              stage: chosen(stage),
              reason: chosen(verdict),
              limit: 30,
              cursor: pageParam,
            }),
          ),
          signal,
        ),
      getNextPageParam: (last) => last.nextCursor ?? undefined,
      staleTime: 60_000,
      retry: false,
      refetchOnWindowFocus: false,
    }),
});
