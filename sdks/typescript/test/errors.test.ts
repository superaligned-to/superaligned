import { Effect, Exit, Fiber } from 'effect'
import { describe, expect, it } from 'vitest'
import { type BfmError, makeBfmClient, runPromise } from '../src/index.ts'
import { json, mockFetch, never } from './mock-fetch.ts'

const clientOf = (
  fetch: typeof globalThis.fetch,
  extra?: { timeoutMs?: number; bearer?: string },
) => Effect.runPromise(makeBfmClient({ baseUrl: 'http://127.0.0.1:9', fetch, ...extra }))

const failureOf = <A>(effect: Effect.Effect<A, BfmError>) => Effect.runPromise(Effect.flip(effect))

const envelope = (code: string, message: string) => ({ error: { code, message } })

describe('server errors', () => {
  const cases: ReadonlyArray<readonly [number, string, string]> = [
    [400, 'invalid_request', 'InvalidRequest'],
    [401, 'unauthenticated', 'Unauthenticated'],
    [403, 'forbidden', 'Forbidden'],
    [404, 'not_found', 'NotFound'],
    [409, 'conflict', 'Conflict'],
    [413, 'too_large', 'TooLarge'],
    [400, 'cursor_invalid', 'CursorInvalid'],
    [503, 'unavailable', 'Unavailable'],
    [500, 'internal', 'Internal'],
  ]
  for (const [status, code, tag] of cases) {
    it(`maps ${code} to ${tag}`, async () => {
      const m = mockFetch(() => json(envelope(code, 'nope'), { status }))
      const err = await failureOf((await clientOf(m.fetch)).health())
      expect(err._tag).toBe(tag)
      expect(err.message).toBe('nope')
    })
  }

  it('reads Retry-After on a 429', async () => {
    const m = mockFetch(() =>
      json(envelope('rate_limited', 'full'), { status: 429, headers: { 'retry-after': '30' } }),
    )
    const err = await failureOf((await clientOf(m.fetch)).health())
    expect(err._tag === 'RateLimited' && err.retryAfterSeconds).toBe(30)
  })

  it('falls back to the status when the body is not the error envelope', async () => {
    const m = mockFetch(() => new Response('boom: secret detail', { status: 502 }))
    const err = await failureOf((await clientOf(m.fetch)).health())
    expect(err._tag).toBe('Unavailable')
    expect(err.message).toBe('the server answered 502')
  })
})

describe('client failures', () => {
  it('rejects bad configuration before any request', async () => {
    const bad = [
      { baseUrl: 'not a url' },
      { baseUrl: 'ftp://host' },
      { baseUrl: 'http://h', bearer: 'has space' },
      { baseUrl: 'http://h', onBehalfOf: '' },
      { baseUrl: 'http://h', onBehalfOf: 'has space' },
      { baseUrl: 'http://h', timeoutMs: 0 },
    ]
    for (const opts of bad) {
      const err = await Effect.runPromise(Effect.flip(makeBfmClient(opts)))
      expect(err._tag).toBe('ConfigError')
    }
  })

  it('refuses invalid input without sending', async () => {
    const m = mockFetch(() => json({}))
    const c = await clientOf(m.fetch)
    const bad: ReadonlyArray<Effect.Effect<unknown, BfmError>> = [
      c.health({ onBehalfOf: 'bad token' }),
      c.recalls.run({ prompt: 'x', limit: -1 }),
      c.recalls.feedback({ memoryIds: [], verdict: 'used' }),
      c.recalls.feedback({
        memoryIds: Array.from({ length: 51 }, (_, i) => `m${i}`),
        verdict: 'used',
      }),
      c.ingest.send([]),
      c.turns.send({ sessionKey: 's', role: 'system' as 'user', content: 'x' }),
    ]
    for (const effect of bad) {
      expect((await failureOf(effect))._tag).toBe('InvalidRequest')
    }
    expect(m.calls).toHaveLength(0)
  })

  it('refuses a body over 1,000,000 bytes without sending', async () => {
    const m = mockFetch(() => json({ id: 'mem-1', duplicate: false }))
    const c = await clientOf(m.fetch)
    const big = await failureOf(
      c.memories.write({ content: 'a'.repeat(1_000_001), category: 'fact' }),
    )
    expect(big._tag).toBe('TooLarge')
    expect(m.calls).toHaveLength(0)
    await Effect.runPromise(c.memories.write({ content: 'a'.repeat(999_000), category: 'fact' }))
    expect(m.calls).toHaveLength(1)
  })

  it('reports a response that does not match its schema as DecodeError', async () => {
    const m = mockFetch(() => json({ extracted: 'a private prompt' }))
    const err = await failureOf(
      (await clientOf(m.fetch)).turns.send({ sessionKey: 's', role: 'user', content: 'x' }),
    )
    expect(err._tag).toBe('DecodeError')
    expect(String(err)).not.toContain('private prompt')
  })

  it('reports an unreachable server as TransportError with sent true', async () => {
    const fetch: typeof globalThis.fetch = () =>
      Promise.reject(
        new TypeError('fetch failed', {
          cause: Object.assign(new Error('x'), { code: 'ECONNREFUSED' }),
        }),
      )
    const err = await failureOf((await clientOf(fetch)).health())
    expect(err).toMatchObject({ _tag: 'TransportError', sent: true })
    expect(err.message).toContain('ECONNREFUSED')
  })

  it('times out, with the request marked as sent', async () => {
    const m = mockFetch(never)
    const err = await failureOf((await clientOf(m.fetch, { timeoutMs: 30 })).health())
    expect(err).toMatchObject({ _tag: 'TimeoutError', sent: true })
  })

  it('lets a call override the timeout', async () => {
    const m = mockFetch(never)
    const err = await failureOf((await clientOf(m.fetch)).health({ timeoutMs: 20 }))
    expect(err._tag).toBe('TimeoutError')
  })

  it('maps a caller AbortSignal to CancelledError', async () => {
    const m = mockFetch(never)
    const ctl = new AbortController()
    const run = failureOf((await clientOf(m.fetch)).health({ signal: ctl.signal }))
    setTimeout(() => ctl.abort(), 20)
    expect((await run)._tag).toBe('CancelledError')
  })

  it('aborts the request when the fiber is interrupted', async () => {
    let seen: AbortSignal | undefined
    const fetch: typeof globalThis.fetch = (_url, init) => {
      seen = init?.signal ?? undefined
      return new Promise<Response>(() => undefined)
    }
    const c = await clientOf(fetch)
    const fiber = Effect.runFork(c.health())
    await new Promise((r) => setTimeout(r, 20))
    await Effect.runPromise(Fiber.interrupt(fiber))
    expect(seen?.aborted).toBe(true)
    expect(Exit.isFailure(await Effect.runPromise(Fiber.await(fiber)))).toBe(true)
  })

  it('never puts the token or the prompt in an error message', async () => {
    const m = mockFetch(() => json(envelope('internal', 'failed'), { status: 500 }))
    const c = await clientOf(m.fetch, { bearer: 'secret-token' })
    const err = await failureOf(c.recalls.run({ prompt: 'my private prompt' }))
    expect(String(err)).not.toContain('secret-token')
    expect(String(err)).not.toContain('private prompt')
    expect(err.message).not.toContain('secret-token')
  })
})

describe('runPromise', () => {
  it('resolves with the value', async () => {
    const m = mockFetch(() => json({ ok: true }))
    const c = await runPromise(makeBfmClient({ baseUrl: 'http://127.0.0.1:9', fetch: m.fetch }))
    expect(await runPromise(c.health())).toEqual({ ok: true })
  })

  it('rejects with the typed failure', async () => {
    const m = mockFetch(() => json(envelope('not_found', 'gone'), { status: 404 }))
    const c = await runPromise(makeBfmClient({ baseUrl: 'http://127.0.0.1:9', fetch: m.fetch }))
    await expect(runPromise(c.memories.get('x'))).rejects.toMatchObject({ _tag: 'NotFound' })
  })
})
