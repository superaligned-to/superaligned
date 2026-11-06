import { Cause, Data, Effect, Either, Option, Runtime, Schema } from "effect";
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

export class ApiInputError extends Data.TaggedError("ApiInputError")<{
  input: string;
  cause: unknown;
  message: string;
}> {}

export class ApiTransportError extends Data.TaggedError("ApiTransportError")<{
  url: string;
  cause: unknown;
  message: string;
}> {}

export class ApiHttpError extends Data.TaggedError("ApiHttpError")<{
  url: string;
  status: number;
  statusText: string;
  correlationId: string | null;
  message: string;
}> {}

export class ApiJsonError extends Data.TaggedError("ApiJsonError")<{
  url: string;
  status: number;
  correlationId: string | null;
  cause: unknown;
  message: string;
}> {}

export class ApiDecodeError extends Data.TaggedError("ApiDecodeError")<{
  url: string;
  status: number;
  correlationId: string | null;
  cause: unknown;
  message: string;
}> {}

export class ApiAborted extends Data.TaggedError("ApiAborted")<{
  message: string;
}> {}

export type ApiError = ApiInputError | ApiTransportError | ApiHttpError | ApiJsonError | ApiDecodeError | ApiAborted;

export function isApiError(error: unknown): error is ApiError {
  return (
    error instanceof ApiInputError ||
    error instanceof ApiTransportError ||
    error instanceof ApiHttpError ||
    error instanceof ApiJsonError ||
    error instanceof ApiDecodeError ||
    error instanceof ApiAborted
  );
}

export function apiErrorMessage(error: unknown): string {
  if (isApiError(error)) {
    return error.message;
  }

  if (Runtime.isFiberFailure(error)) {
    const failure = Cause.failureOption(error[Runtime.FiberFailureCauseId]);

    if (Option.isSome(failure) && isApiError(failure.value)) {
      return failure.value.message;
    }
  }

  return error instanceof Error ? error.message : "The request failed";
}

export interface GraphApi {
  graph(namespace?: string): Effect.Effect<GraphPayload, ApiError>;

  recall(input: RecallInput): Effect.Effect<RecallResult, ApiError>;

  journal(namespace: string, query: JournalQuery): Effect.Effect<RecallJournalSlice, ApiError>;
}

const HttpErrorBody = Schema.Struct({ error: Schema.String });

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
  function request<A, I>(schema: Schema.Schema<A, I>, url: string, init: RequestInit = {}): Effect.Effect<A, ApiError> {
    return Effect.gen(function* () {
      // Keep fetch and body consumption in one interruptible resource lifetime.
      const { response, body } = yield* Effect.tryPromise({
        try: async (signal) => {
          const response = await fetchPort(url, { ...init, signal });
          const body = await response.text();

          return { response, body };
        },
        catch: (cause) =>
          cause instanceof Error && cause.name === "AbortError"
            ? new ApiAborted({ message: `Request cancelled: ${url}` })
            : new ApiTransportError({
                url,
                cause,
                message: `Could not read ${url}: ${cause instanceof Error ? cause.message : "network failure"}`,
              }),
      });
      const correlationId = response.headers.get("x-request-id") ?? response.headers.get("x-correlation-id");

      if (!response.ok) {
        const decoded = Schema.decodeUnknownEither(Schema.parseJson(HttpErrorBody))(body);
        const detail = Either.isRight(decoded) ? decoded.right.error : response.statusText;

        return yield* Effect.fail(
          new ApiHttpError({
            url,
            status: response.status,
            statusText: response.statusText,
            correlationId,
            message: `Request failed (${response.status}${detail ? `: ${detail}` : ""}): ${url}`,
          }),
        );
      }

      const parsed = yield* Effect.try({
        try: (): unknown => JSON.parse(body),
        catch: (cause) =>
          new ApiJsonError({
            url,
            status: response.status,
            correlationId,
            cause,
            message: `Invalid JSON from ${url} (HTTP ${response.status})`,
          }),
      });

      return yield* Schema.decodeUnknown(schema)(parsed).pipe(
        Effect.mapError(
          (cause) =>
            new ApiDecodeError({
              url,
              status: response.status,
              correlationId,
              cause,
              message: `Invalid response from ${url} (HTTP ${response.status}): ${cause.message}`,
            }),
        ),
      );
    });
  }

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
