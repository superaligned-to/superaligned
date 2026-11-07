import { Cause, Data, Option, Runtime } from "effect";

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
