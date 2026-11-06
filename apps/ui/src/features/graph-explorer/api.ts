import { Effect, Schema } from "effect";
import type { ApiError } from "../../api/errors.ts";
import { ApiInputError } from "../../api/errors.ts";
import { createRequest } from "../../api/request.ts";
import { GraphPayload } from "../../graph/index.ts";

export { GraphPayload } from "../../graph/index.ts";

const NonBlank = Schema.String.pipe(
  Schema.filter((value) => value.trim().length > 0, {
    message: () => "Expected non-blank text",
  }),
);

const Count = Schema.Number.pipe(Schema.int(), Schema.nonNegative());

const Scored = Schema.Struct({ id: Schema.String, score: Schema.Finite });

const Scores = Schema.mutable(Schema.Array(Scored));

export const TraceHit = Schema.Struct({
  id: Schema.String,
  score: Schema.Finite,
  hops: Count,
  from: Schema.optionalWith(Schema.String, { exact: true }),
  via: Schema.optionalWith(Schema.String, { exact: true }),
});

export type TraceHit = typeof TraceHit.Type;

export const RecallResult = Schema.Struct({
  context: Schema.String,
  includedMemories: Schema.mutable(
    Schema.Array(
      Schema.Struct({
        id: Schema.String,
        locator: Schema.optionalWith(Schema.String, { exact: true }),
      }),
    ),
  ),
  truncated: Schema.Boolean,
  degraded: Schema.Boolean,
  degradedReason: Schema.optionalWith(Schema.String, { exact: true }),
  seedCount: Count,
  expandedCount: Count,
  omitted: Schema.optionalWith(Schema.mutable(Schema.Array(Schema.String)), { exact: true }),
  janitor: Schema.optionalWith(
    Schema.Struct({
      at: Schema.String,
      runId: Schema.String,
      archived: Count,
      entityMerges: Count,
    }),
    { exact: true },
  ),
  trace: Schema.optionalWith(
    Schema.Struct({
      lexical: Schema.optionalWith(Scores, { exact: true }),
      vector: Schema.optionalWith(Scores, { exact: true }),
      merged: Schema.optionalWith(Scores, { exact: true }),
      walk: Schema.mutable(Schema.Array(TraceHit)),
      dropped: Schema.optionalWith(
        Schema.mutable(Schema.Array(Schema.Struct({ id: Schema.String, reason: Schema.String }))),
        { exact: true },
      ),
      ranked: Schema.optionalWith(Scores, { exact: true }),
      selected: Scores,
    }),
    { exact: true },
  ),
});

export type RecallResult = typeof RecallResult.Type;

export const RecallJournalEntry = Schema.Struct({
  at: Schema.String,
  seq: Count,
  tokenId: Schema.String,
  namespace: Schema.String,
  sessionKey: Schema.optionalWith(Schema.String, { exact: true }),
  context: Schema.optionalWith(Schema.String, { exact: true }),
  contextHash: Schema.optionalWith(Schema.String, { exact: true }),
  prompt: Schema.optionalWith(Schema.String, { exact: true }),
  promptHash: Schema.optionalWith(Schema.String, { exact: true }),
  params: Schema.optionalWith(
    Schema.Struct({
      budgetTokens: Schema.Finite,
      limit: Schema.Finite,
      maxHops: Schema.Finite,
      beamWidth: Schema.Finite,
      minScore: Schema.Finite,
      hopDecay: Schema.Finite,
      mmrLambda: Schema.Finite,
    }),
    { exact: true },
  ),
  seeds: Scores,
  walk: Schema.optionalWith(Schema.mutable(Schema.Array(TraceHit)), { exact: true }),
  selectedIds: Schema.mutable(Schema.Array(Schema.String)),
  scores: Schema.optionalWith(Schema.Record({ key: Schema.String, value: Schema.Finite }), { exact: true }),
  packedTokens: Schema.Finite,
  truncated: Schema.Boolean,
  latencyMs: Schema.Finite,
  rerank: Schema.optionalWith(
    Schema.Struct({
      provider: Schema.String,
      model: Schema.optionalWith(Schema.String, { exact: true }),
      latencyMs: Schema.Finite,
      outcome: Schema.String,
      error: Schema.optionalWith(Schema.String, { exact: true }),
      probs: Schema.mutable(Schema.Array(Schema.Struct({ id: Schema.String, p: Schema.NullOr(Schema.Finite) }))),
      kept: Count,
    }),
    { exact: true },
  ),
});

export type RecallJournalEntry = typeof RecallJournalEntry.Type;

export const RecallJournalSlice = Schema.Struct({
  namespace: Schema.String,
  entries: Schema.mutable(Schema.Array(RecallJournalEntry)),
  cursor: Schema.NullOr(Schema.String),
  limit: Count,
  clamped: Schema.Boolean,
});

export type RecallJournalSlice = typeof RecallJournalSlice.Type;

export const JournalQuery = Schema.Struct({
  cursor: Schema.optionalWith(NonBlank, { exact: true }),
  limit: Schema.Number.pipe(Schema.int(), Schema.positive()),
});

export type JournalQuery = typeof JournalQuery.Type;

export const RecallInputSchema = Schema.Struct({
  prompt: NonBlank,
  namespace: NonBlank,
  sessionKey: NonBlank,
  trace: Schema.Literal(true),
});

export type RecallInput = typeof RecallInputSchema.Type;

export interface GraphApi {
  graph(namespace?: string): Effect.Effect<GraphPayload, ApiError>;

  recall(input: RecallInput): Effect.Effect<RecallResult, ApiError>;

  journal(namespace: string, query: JournalQuery): Effect.Effect<RecallJournalSlice, ApiError>;
}

function validate<A, I>(schema: Schema.Schema<A, I>, input: unknown, name: string): Effect.Effect<A, ApiInputError> {
  return Schema.decodeUnknown(schema)(input).pipe(
    Effect.mapError(
      (cause) =>
        new ApiInputError({
          input: name,
          cause,
          message: `Invalid ${name}: ${cause.message}`,
        }),
    ),
  );
}

export function createGraphApi(fetchPort: typeof fetch): GraphApi {
  const request = createRequest(fetchPort);

  return {
    graph: (namespace) =>
      validate(Schema.UndefinedOr(NonBlank), namespace, "graph namespace").pipe(
        Effect.flatMap((selected) =>
          request(
            GraphPayload,
            selected === undefined ? "/v1/graph" : `/v1/graph?${new URLSearchParams({ namespace: selected })}`,
          ),
        ),
      ),

    recall: (input) =>
      validate(RecallInputSchema, input, "recall input").pipe(
        Effect.flatMap((decoded) =>
          request(RecallResult, "/v1/recall", {
            method: "POST",
            headers: { "Content-Type": "application/json" },
            body: JSON.stringify(decoded),
          }),
        ),
      ),

    journal: (namespace, query) =>
      Effect.gen(function* () {
        const selected = yield* validate(NonBlank, namespace, "journal namespace");
        const decoded = yield* validate(JournalQuery, query, "journal query");

        const params = new URLSearchParams({ namespace: selected, limit: String(decoded.limit) });

        if (decoded.cursor !== undefined) {
          params.set("cursor", decoded.cursor);
        }

        return yield* request(RecallJournalSlice, `/v1/recall-journal?${params}`);
      }),
  };
}

export const journalId = (entry: RecallJournalEntry): string => `${entry.at}:${entry.seq}:${entry.tokenId}`;

export const compareEntries = (a: RecallJournalEntry, b: RecallJournalEntry): number =>
  a.at.localeCompare(b.at) || a.seq - b.seq || a.tokenId.localeCompare(b.tokenId);
