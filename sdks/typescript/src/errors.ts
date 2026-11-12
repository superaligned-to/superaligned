import { Data } from 'effect'

interface Failure {
  readonly message: string
  readonly status?: number
}

export class InvalidRequest extends Data.TaggedError('InvalidRequest')<Failure> {}

export class Unauthenticated extends Data.TaggedError('Unauthenticated')<Failure> {}

export class Forbidden extends Data.TaggedError('Forbidden')<Failure> {}

export class NotFound extends Data.TaggedError('NotFound')<Failure> {}

export class Conflict extends Data.TaggedError('Conflict')<Failure> {}

export class TooLarge extends Data.TaggedError('TooLarge')<Failure> {}

export class RateLimited extends Data.TaggedError('RateLimited')<
  Failure & { readonly retryAfterSeconds?: number }
> {}

export class CursorInvalid extends Data.TaggedError('CursorInvalid')<Failure> {}

export class Unavailable extends Data.TaggedError('Unavailable')<Failure> {}

export class Internal extends Data.TaggedError('Internal')<Failure> {}

export class NotAvailableOnEdition extends Data.TaggedError('NotAvailableOnEdition')<Failure> {}

export class ConfigError extends Data.TaggedError('ConfigError')<{ readonly message: string }> {}

export class TransportError extends Data.TaggedError('TransportError')<{
  readonly message: string
  readonly sent: boolean
}> {}

export class TimeoutError extends Data.TaggedError('TimeoutError')<{
  readonly message: string
  readonly sent: boolean
}> {}

export class CancelledError extends Data.TaggedError('CancelledError')<{
  readonly message: string
  readonly sent: boolean
}> {}

export class DecodeError extends Data.TaggedError('DecodeError')<{
  readonly message: string
  readonly operation: string
}> {}

export type ServerError =
  | InvalidRequest
  | Unauthenticated
  | Forbidden
  | NotFound
  | Conflict
  | TooLarge
  | RateLimited
  | CursorInvalid
  | Unavailable
  | Internal
  | NotAvailableOnEdition

export type BfmError =
  | ServerError
  | ConfigError
  | TransportError
  | TimeoutError
  | CancelledError
  | DecodeError

const byCode = (code: string, failure: Failure): ServerError | undefined => {
  switch (code) {
    case 'invalid_request':
      return new InvalidRequest(failure)
    case 'unauthenticated':
      return new Unauthenticated(failure)
    case 'forbidden':
      return new Forbidden(failure)
    case 'not_found':
      return new NotFound(failure)
    case 'conflict':
      return new Conflict(failure)
    case 'too_large':
      return new TooLarge(failure)
    case 'cursor_invalid':
      return new CursorInvalid(failure)
    case 'unavailable':
      return new Unavailable(failure)
    case 'internal':
      return new Internal(failure)
    case 'not_available_on_edition':
      return new NotAvailableOnEdition(failure)
    default:
      return undefined
  }
}

const byStatus = (status: number, failure: Failure): ServerError => {
  switch (status) {
    case 400:
      return new InvalidRequest(failure)
    case 401:
      return new Unauthenticated(failure)
    case 403:
      return new Forbidden(failure)
    case 404:
      return new NotFound(failure)
    case 409:
      return new Conflict(failure)
    case 413:
      return new TooLarge(failure)
    case 502:
    case 503:
    case 504:
      return new Unavailable(failure)
    default:
      return new Internal(failure)
  }
}

export const serverError = (
  status: number,
  code: string | undefined,
  message: string,
  retryAfterSeconds: number | undefined,
): ServerError => {
  const failure = { message, status }
  if (code === 'rate_limited' || status === 429) {
    return retryAfterSeconds === undefined
      ? new RateLimited(failure)
      : new RateLimited({ ...failure, retryAfterSeconds })
  }
  return (code === undefined ? undefined : byCode(code, failure)) ?? byStatus(status, failure)
}
