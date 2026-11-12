import { Effect } from 'effect'
import { describe, expect, it } from 'vitest'
import { makeBfmClient } from '../src/index.ts'
import { json, mockFetch } from './mock-fetch.ts'

const clientOf = (
  fetch: typeof globalThis.fetch,
  extra?: { namespace?: string; bearer?: string },
) => Effect.runPromise(makeBfmClient({ baseUrl: 'http://127.0.0.1:9/', fetch, ...extra }))

describe('requests', () => {
  it('health reads GET /v1/health and sends no namespace without a default', async () => {
    const m = mockFetch(() => json({ ok: true }))
    const c = await clientOf(m.fetch)
    expect(await Effect.runPromise(c.health())).toEqual({ ok: true })
    expect(m.calls[0]?.url.pathname).toBe('/v1/health')
    expect(m.calls[0]?.url.search).toBe('')
    expect(m.calls[0]?.headers.get('authorization')).toBeNull()
  })

  it('sends the default namespace and lets a call override it', async () => {
    const m = mockFetch(() => json({ items: ['a'], nextCursor: null, total: 1 }))
    const c = await clientOf(m.fetch, { namespace: 'team' })
    await Effect.runPromise(c.namespaces.list({ limit: 5 }))
    await Effect.runPromise(c.namespaces.list({ namespace: 'other', cursor: 'c1' }))
    expect(m.calls[0]?.url.search).toBe('?limit=5&namespace=team')
    expect(m.calls[1]?.url.searchParams.get('namespace')).toBe('other')
    expect(m.calls[1]?.url.searchParams.get('cursor')).toBe('c1')
  })

  it('sends the bearer token only when set', async () => {
    const m = mockFetch(() => json({ ok: true }))
    const c = await clientOf(m.fetch, { bearer: 'tok-1' })
    await Effect.runPromise(c.health())
    expect(m.calls[0]?.headers.get('authorization')).toBe('Bearer tok-1')
  })

  it('memories.write posts the memory and returns the id', async () => {
    const m = mockFetch(() => json({ id: 'mem-1', duplicate: false }))
    const c = await clientOf(m.fetch)
    const out = await Effect.runPromise(
      c.memories.write({ content: 'Use PostgreSQL.', category: 'decision' }),
    )
    expect(out).toEqual({ id: 'mem-1', duplicate: false })
    expect(m.calls[0]?.method).toBe('POST')
    expect(m.calls[0]?.body).toEqual({ content: 'Use PostgreSQL.', category: 'decision' })
    expect(m.calls[0]?.headers.get('content-type')).toBe('application/json')
  })

  it('memories.list and memories.search send their filters', async () => {
    const m = mockFetch(() => json({ items: [], nextCursor: null, total: 0, limit: 10 }))
    const c = await clientOf(m.fetch)
    await Effect.runPromise(
      c.memories.list({ category: 'decision', sort: 'created', verbose: true }),
    )
    await Effect.runPromise(c.memories.search({ q: 'datastore', limit: 10 }))
    expect(m.calls[0]?.url.searchParams.get('category')).toBe('decision')
    expect(m.calls[0]?.url.searchParams.get('sort')).toBe('created')
    expect(m.calls[0]?.url.searchParams.get('verbose')).toBe('true')
    expect(m.calls[1]?.url.searchParams.get('q')).toBe('datastore')
    expect(m.calls[1]?.url.searchParams.get('limit')).toBe('10')
  })

  it('memories.get and memories.forget escape the id', async () => {
    const m = mockFetch((s) =>
      s.method === 'DELETE'
        ? json({ forgotten: true })
        : json({ content: 'x', frontmatter: { id: 'a/b' } }),
    )
    const c = await clientOf(m.fetch)
    const file = await Effect.runPromise(c.memories.get('a/b'))
    expect(file.content).toBe('x')
    expect(await Effect.runPromise(c.memories.forget('a/b'))).toEqual({ forgotten: true })
    expect(m.calls[0]?.url.pathname).toBe('/v1/memories/a%2Fb')
    expect(m.calls[1]?.method).toBe('DELETE')
    expect(m.calls[1]?.headers.get('content-type')).toBe('application/json')
  })

  it('recalls.run posts the prompt and decodes the context', async () => {
    const m = mockFetch(() =>
      json({
        context: '- Use PostgreSQL.',
        truncated: false,
        includedMemories: [{ id: 'mem-1' }],
        omitted: [],
        degraded: false,
        settings: { budgetTokens: 4000 },
        memories: [{ id: 'mem-1', content: 'Use PostgreSQL.' }],
      }),
    )
    const c = await clientOf(m.fetch)
    const out = await Effect.runPromise(
      c.recalls.run({ prompt: 'Which datastore?', trace: true, limit: 3 }),
    )
    expect(out.context).toBe('- Use PostgreSQL.')
    expect(out.memories?.[0]?.id).toBe('mem-1')
    expect(m.calls[0]?.url.pathname).toBe('/v1/recalls')
    expect(m.calls[0]?.body).toEqual({ prompt: 'Which datastore?', trace: true, limit: 3 })
  })

  it('recalls.list and recalls.feedback use their routes', async () => {
    const m = mockFetch((s) =>
      s.method === 'POST'
        ? json({ accepted: ['mem-1'], dropped: [] })
        : json({ items: [], nextCursor: null }),
    )
    const c = await clientOf(m.fetch)
    await Effect.runPromise(c.recalls.list({ since: '2026-11-01T00:00:00Z', view: 'summary' }))
    const out = await Effect.runPromise(
      c.recalls.feedback({ memoryIds: ['mem-1'], verdict: 'used' }),
    )
    expect(out.accepted).toEqual(['mem-1'])
    expect(m.calls[0]?.url.searchParams.get('view')).toBe('summary')
    expect(m.calls[1]?.url.pathname).toBe('/v1/recalls/feedback')
  })

  it('turns.send posts a turn', async () => {
    const m = mockFetch(() => json({ extracted: 2 }))
    const c = await clientOf(m.fetch)
    const out = await Effect.runPromise(
      c.turns.send({ sessionKey: 's1', role: 'user', content: 'We chose sqlite.' }),
    )
    expect(out.extracted).toBe(2)
    expect(m.calls[0]?.body).toEqual({
      sessionKey: 's1',
      role: 'user',
      content: 'We chose sqlite.',
    })
  })

  it('ingest.send wraps one item in a batch and returns 202, 207 and 422 bodies', async () => {
    const body = (status: string) => ({
      results: [{ index: 0, status }],
      accepted: 0,
      duplicate: 0,
      rejected: 1,
      depth: 3,
      credit: 10,
    })
    const item = { source: 'ci', kind: 'event', payload: { text: 'build passed' } } as const
    for (const code of [202, 207, 422]) {
      const m = mockFetch(() => json(body('rejected'), { status: code }))
      const c = await clientOf(m.fetch)
      const out = await Effect.runPromise(c.ingest.send(item))
      expect(out.rejected).toBe(1)
      expect(m.calls[0]?.body).toEqual({ items: [item] })
    }
    const m = mockFetch(() => json(body('accepted'), { status: 202 }))
    const c = await clientOf(m.fetch)
    await Effect.runPromise(c.ingest.send([item, item]))
    expect(m.calls[0]?.body).toEqual({ items: [item, item] })
  })
})
