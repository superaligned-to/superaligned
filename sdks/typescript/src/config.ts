import { Effect } from 'effect'
import { ConfigError } from './errors.ts'

const DEFAULT_TIMEOUT_MS = 30_000
export const MAX_REQUEST_BYTES = 1_000_000

const TOKEN_PATTERN = /^[\x21-\x7e]+$/

export const isValidToken = (value: string): boolean => TOKEN_PATTERN.test(value)

const MAX_TIMEOUT_MS = 4_294_967_295

export const isValidTimeout = (ms: number): boolean =>
  Number.isInteger(ms) && ms > 0 && ms <= MAX_TIMEOUT_MS

export interface SuperalignedOptions {
  readonly baseUrl: string
  readonly bearer?: string
  readonly onBehalfOf?: string
  readonly graph?: string
  readonly timeoutMs?: number
  readonly fetch?: typeof globalThis.fetch
}

export interface RequestOptions {
  readonly timeoutMs?: number
  readonly signal?: AbortSignal
  readonly onBehalfOf?: string
}

export interface Settings {
  readonly base: string
  readonly bearer: string | undefined
  readonly onBehalfOf: string | undefined
  readonly graph: string | undefined
  readonly timeoutMs: number
  readonly fetch: typeof globalThis.fetch
}

const fail = (message: string) => Effect.fail(new ConfigError({ message }))

export const parseSettings = (opts: SuperalignedOptions): Settings | ConfigError => {
  const url = URL.parse(opts.baseUrl)
  if (url === null || (url.protocol !== 'http:' && url.protocol !== 'https:')) {
    return new ConfigError({ message: 'baseUrl must be an http or https URL' })
  }
  if (opts.bearer !== undefined && !isValidToken(opts.bearer)) {
    return new ConfigError({
      message: 'bearer must be a non-empty token without spaces or control characters',
    })
  }
  if (opts.onBehalfOf !== undefined && !isValidToken(opts.onBehalfOf)) {
    return new ConfigError({
      message: 'onBehalfOf must be a non-empty token id without spaces or control characters',
    })
  }
  if (opts.graph !== undefined && opts.graph.trim().length === 0) {
    return new ConfigError({ message: 'graph must be a non-empty string' })
  }
  const timeoutMs = opts.timeoutMs ?? DEFAULT_TIMEOUT_MS
  if (!isValidTimeout(timeoutMs)) {
    return new ConfigError({ message: 'timeoutMs must be a positive integer' })
  }
  return {
    base: opts.baseUrl.replace(/\/+$/, ''),
    bearer: opts.bearer,
    onBehalfOf: opts.onBehalfOf,
    graph: opts.graph,
    timeoutMs,
    fetch: opts.fetch ?? globalThis.fetch,
  }
}

export const settingsOf = (opts: SuperalignedOptions): Effect.Effect<Settings, ConfigError> => {
  const parsed = parseSettings(opts)
  if (parsed instanceof ConfigError) {
    return fail(parsed.message)
  }
  return Effect.succeed(parsed)
}
