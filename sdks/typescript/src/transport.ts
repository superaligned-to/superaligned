import { Effect, Schema } from 'effect'
import { isValidToken, MAX_REQUEST_BYTES, type RequestOptions, type Settings } from './config.ts'
import {
  type BfmError,
  CancelledError,
  DecodeError,
  InvalidRequest,
  serverError,
  TimeoutError,
  TooLarge,
  TransportError,
} from './errors.ts'
import type { Operation } from './operations.ts'

type Query = Readonly<Record<string, string | number | boolean | undefined>>

interface Reply {
  readonly status: number
  readonly retryAfter: string | null
  readonly text: string
}

export interface CallSpec {
  readonly op: Operation
  readonly path?: string
  readonly query?: Query
  readonly body?: unknown
  readonly accept?: readonly number[]
}

export interface Call<S extends Schema.Constraint> extends CallSpec {
  readonly response: S
}

export const pathOf = (op: Operation, id: string): string =>
  op.path.replace('{id}', encodeURIComponent(id))

export const graphPathOf = (op: Operation, graph: string, id?: string): string => {
  const withGraph = op.path.replace('{graph}', encodeURIComponent(graph))
  return id === undefined ? withGraph : withGraph.replace('{id}', encodeURIComponent(id))
}

export const validated = <S extends Schema.Constraint & { readonly DecodingServices: never }>(
  schema: S,
  input: unknown,
  what: string,
): Effect.Effect<S['Type'], InvalidRequest> =>
  Schema.decodeUnknownEffect(schema)(input).pipe(
    Effect.mapError(() => new InvalidRequest({ message: `the ${what} is not valid` })),
  )

const failureOf = (
  cause: unknown,
  sent: boolean,
  timeout: AbortSignal,
  caller: AbortSignal | undefined,
): BfmError => {
  if (timeout.aborted) {
    return new TimeoutError({ message: 'the request timed out', sent })
  }
  if (caller?.aborted === true) {
    return new CancelledError({ message: 'the request was cancelled', sent })
  }
  const code =
    cause instanceof Error && cause.cause instanceof Error && 'code' in cause.cause
      ? String(cause.cause.code)
      : undefined
  return new TransportError({
    message:
      code === undefined ? 'could not reach the server' : `could not reach the server (${code})`,
    sent,
  })
}

const parseJson = (text: string): unknown => {
  try {
    return JSON.parse(text)
  } catch {
    return undefined
  }
}

const errorOf = (reply: Reply): BfmError => {
  const body = parseJson(reply.text)
  const envelope = Schema.decodeUnknownResult(
    Schema.Struct({
      error: Schema.Struct({ code: Schema.String, message: Schema.String }),
    }),
  )(body)
  const retry = reply.retryAfter === null ? Number.NaN : Number(reply.retryAfter)
  const retryAfter = Number.isFinite(retry) ? retry : undefined
  return envelope._tag === 'Success'
    ? serverError(
        reply.status,
        envelope.success.error.code,
        envelope.success.error.message,
        retryAfter,
      )
    : serverError(reply.status, undefined, `the server answered ${reply.status}`, retryAfter)
}

const sendRaw = (
  settings: Settings,
  spec: CallSpec,
  acceptHeader: string,
  opts: RequestOptions | undefined,
): Effect.Effect<Reply, BfmError> =>
  Effect.suspend(() => {
    const onBehalfOf = opts?.onBehalfOf ?? settings.onBehalfOf
    if (opts?.onBehalfOf !== undefined && !isValidToken(opts.onBehalfOf)) {
      return Effect.fail(
        new InvalidRequest({
          message: 'onBehalfOf must be a non-empty token id without spaces or control characters',
        }),
      )
    }
    const json = spec.body === undefined ? undefined : JSON.stringify(spec.body)
    if (json !== undefined && new TextEncoder().encode(json).byteLength > MAX_REQUEST_BYTES) {
      return Effect.fail(
        new TooLarge({ message: `the request body is over ${MAX_REQUEST_BYTES} bytes` }),
      )
    }
    const params = new URLSearchParams()
    for (const [k, v] of Object.entries(spec.query ?? {})) {
      if (v !== undefined) {
        params.set(k, String(v))
      }
    }
    const query = params.size === 0 ? '' : `?${params.toString()}`
    const url = `${settings.base}${spec.path ?? spec.op.path}${query}`
    const headers: Record<string, string> = { accept: acceptHeader }
    if (spec.op.method !== 'GET') {
      headers['content-type'] = 'application/json'
    }
    if (settings.bearer !== undefined) {
      headers.authorization = `Bearer ${settings.bearer}`
    }
    if (onBehalfOf !== undefined) {
      headers['bfm-on-behalf-of'] = onBehalfOf
    }
    const timeout = AbortSignal.timeout(opts?.timeoutMs ?? settings.timeoutMs)
    let sent = false
    const accept = spec.accept ?? [200]
    return Effect.tryPromise({
      try: async (interrupt): Promise<Reply> => {
        const signals = [interrupt, timeout, ...(opts?.signal === undefined ? [] : [opts.signal])]
        sent = true
        const res = await settings.fetch(url, {
          method: spec.op.method,
          headers,
          redirect: 'error',
          signal: AbortSignal.any(signals),
          ...(json === undefined ? {} : { body: json }),
        })
        return {
          status: res.status,
          retryAfter: res.headers.get('retry-after'),
          text: await res.text(),
        }
      },
      catch: (cause) => failureOf(cause, sent, timeout, opts?.signal),
    }).pipe(
      Effect.flatMap((reply) =>
        accept.includes(reply.status) ? Effect.succeed(reply) : Effect.fail(errorOf(reply)),
      ),
    )
  })

export const call = <S extends Schema.Constraint & { readonly DecodingServices: never }>(
  settings: Settings,
  spec: Call<S>,
  opts: RequestOptions | undefined,
): Effect.Effect<S['Type'], BfmError> =>
  sendRaw(settings, spec, 'application/json', opts).pipe(
    Effect.flatMap((reply) =>
      Schema.decodeUnknownEffect(spec.response)(parseJson(reply.text)).pipe(
        Effect.mapError(
          () =>
            new DecodeError({
              message: 'the response does not match the expected shape',
              operation: spec.op.id,
            }),
        ),
      ),
    ),
  )

export const callText = (
  settings: Settings,
  spec: CallSpec,
  acceptHeader: string,
  opts: RequestOptions | undefined,
): Effect.Effect<string, BfmError> =>
  sendRaw(settings, spec, acceptHeader, opts).pipe(Effect.map((reply) => reply.text))
