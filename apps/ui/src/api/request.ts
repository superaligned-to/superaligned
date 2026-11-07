import { Effect, Either, Schema } from "effect";
import type { ApiError } from "./errors.ts";
import { ApiAborted, ApiDecodeError, ApiHttpError, ApiJsonError, ApiTransportError } from "./errors.ts";

export type Request = <A, I>(
  schema: Schema.Schema<A, I>,
  url: string,
  init?: RequestInit,
) => Effect.Effect<A, ApiError>;

const HttpErrorBody = Schema.Struct({ error: Schema.Struct({ code: Schema.String, message: Schema.String }) });

export function createRequest(fetchPort: typeof fetch): Request {
  return <A, I>(schema: Schema.Schema<A, I>, url: string, init: RequestInit = {}): Effect.Effect<A, ApiError> =>
    Effect.gen(function* () {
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
        const detail = Either.isRight(decoded) ? decoded.right.error.message : response.statusText;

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
