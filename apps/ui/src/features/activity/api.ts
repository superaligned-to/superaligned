import { infiniteQueryOptions } from "@tanstack/react-query";
import { Schema } from "effect";
import { path } from "../../api/path.ts";
import { readOptions } from "../../api/read-options.ts";
import type { Request } from "../../api/request.ts";
import { runQuery } from "../../api/run-query.ts";

const Num = Schema.Number;

const Opt = <A, I>(schema: Schema.Schema<A, I>) => Schema.optionalWith(schema, { exact: true });

const Counts = { observes: Num, recalls: Num, packedTokens: Num };

export const Activity = Schema.Struct({
  namespace: Schema.String,
  window: Schema.Struct({ from: Schema.String, to: Schema.String }),
  sessionTotal: Num,
  totals: Schema.Struct({ ...Counts, sessions: Num, unlinked: Num }),
  days: Schema.Array(Schema.Struct({ day: Schema.String, ...Counts })),
  agents: Schema.Array(Schema.Struct({ tokenId: Schema.NullOr(Schema.String), sessions: Num, ...Counts })),
  sessions: Schema.Array(
    Schema.Struct({
      id: Schema.String,
      tokenId: Schema.String,
      sessionKey: Schema.String,
      firstAt: Schema.String,
      lastAt: Schema.String,
      ...Counts,
    }),
  ),
});

export type Activity = typeof Activity.Type;

export const RecallEntry = Schema.Struct({
  at: Schema.String,
  seq: Num,
  tokenId: Schema.String,
  sessionKey: Opt(Schema.String),
  prompt: Opt(Schema.String),
  context: Opt(Schema.String),
  selectedIds: Schema.Array(Schema.String),
  packedTokens: Num,
  truncated: Schema.Boolean,
  latencyMs: Num,
});

export type RecallEntry = typeof RecallEntry.Type;

export const RecallSlice = Schema.Struct({
  entries: Schema.Array(RecallEntry),
  cursor: Schema.NullOr(Schema.String),
});

export const WINDOWS = [
  { value: "1", label: "Last 24 hours" },
  { value: "7", label: "Last 7 days" },
  { value: "30", label: "Last 30 days" },
] as const;

export type ActivityWindow = (typeof WINDOWS)[number]["value"];

const DAY_MS = 86_400_000;

export const activityOptions = (request: Request, namespace: string | undefined, days: ActivityWindow) =>
  readOptions(["activity", namespace, days], () =>
    request(
      Activity,
      path("/v1/activity", {
        namespace,
        since: new Date(Date.now() - Number(days) * DAY_MS).toISOString(),
        limit: 20,
      }),
    ),
  );

export const recallOptions = (request: Request, namespace: string) =>
  infiniteQueryOptions({
    queryKey: ["recalls", namespace],
    initialPageParam: "",
    queryFn: ({ pageParam, signal }) =>
      runQuery(request(RecallSlice, path("/v1/recall-journal", { namespace, limit: 25, cursor: pageParam })), signal),
    getNextPageParam: (last) => last.cursor ?? undefined,
    staleTime: 30_000,
    retry: false,
    refetchOnWindowFocus: false,
  });
