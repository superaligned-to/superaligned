import { Effect } from 'effect'
import { ConfigError } from './errors.ts'

export const DEFAULT_TIMEOUT_MS = 30_000
export const MAX_REQUEST_BYTES = 1_000_000

export interface BfmOptions {
  readonly baseUrl: string
  readonly bearer?: string
  readonly timeoutMs?: number
  readonly fetch?: typeof globalThis.fetch
}

export interface RequestOptions {
  readonly timeoutMs?: number
  readonly signal?: AbortSignal
}

export interface Settings {
  readonly base: string
  readonly bearer: string | undefined
  readonly timeoutMs: number
  readonly fetch: typeof globalThis.fetch
}

const fail = (message: string) => Effect.fail(new ConfigError({ message }))

export const settingsOf = (opts: BfmOptions): Effect.Effect<Settings, ConfigError> => {
  const url = URL.parse(opts.baseUrl)
  if (url === null || (url.protocol !== 'http:' && url.protocol !== 'https:')) {
    return fail('baseUrl must be an http or https URL')
  }
  if (opts.bearer !== undefined && !/^[\x21-\x7e]+$/.test(opts.bearer)) {
    return fail('bearer must be a non-empty token without spaces or control characters')
  }
  const timeoutMs = opts.timeoutMs ?? DEFAULT_TIMEOUT_MS
  if (!Number.isFinite(timeoutMs) || timeoutMs <= 0) {
    return fail('timeoutMs must be a positive number')
  }
  return Effect.succeed({
    base: opts.baseUrl.replace(/\/+$/, ''),
    bearer: opts.bearer,
    timeoutMs,
    fetch: opts.fetch ?? globalThis.fetch,
  })
}
