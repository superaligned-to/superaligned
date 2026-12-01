import { Effect } from 'effect'
import { ConfigError } from './errors.ts'

export const DEFAULT_TIMEOUT_MS = 30_000
export const MAX_REQUEST_BYTES = 1_000_000

const TOKEN_PATTERN = /^[\x21-\x7e]+$/

export const isValidToken = (value: string): boolean => TOKEN_PATTERN.test(value)

export interface SuperalignedOptions {
  readonly baseUrl: string
  readonly bearer?: string
  readonly onBehalfOf?: string
  readonly timeoutMs?: number
  readonly fetch?: typeof globalThis.fetch
}

export type BfmOptions = SuperalignedOptions

export interface RequestOptions {
  readonly timeoutMs?: number
  readonly signal?: AbortSignal
  readonly onBehalfOf?: string
}

export interface Settings {
  readonly base: string
  readonly bearer: string | undefined
  readonly onBehalfOf: string | undefined
  readonly timeoutMs: number
  readonly fetch: typeof globalThis.fetch
}

const fail = (message: string) => Effect.fail(new ConfigError({ message }))

export const settingsOf = (opts: SuperalignedOptions): Effect.Effect<Settings, ConfigError> => {
  const url = URL.parse(opts.baseUrl)
  if (url === null || (url.protocol !== 'http:' && url.protocol !== 'https:')) {
    return fail('baseUrl must be an http or https URL')
  }
  if (opts.bearer !== undefined && !isValidToken(opts.bearer)) {
    return fail('bearer must be a non-empty token without spaces or control characters')
  }
  if (opts.onBehalfOf !== undefined && !isValidToken(opts.onBehalfOf)) {
    return fail('onBehalfOf must be a non-empty token id without spaces or control characters')
  }
  const timeoutMs = opts.timeoutMs ?? DEFAULT_TIMEOUT_MS
  if (!Number.isFinite(timeoutMs) || timeoutMs <= 0) {
    return fail('timeoutMs must be a positive number')
  }
  return Effect.succeed({
    base: opts.baseUrl.replace(/\/+$/, ''),
    bearer: opts.bearer,
    onBehalfOf: opts.onBehalfOf,
    timeoutMs,
    fetch: opts.fetch ?? globalThis.fetch,
  })
}
