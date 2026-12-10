import { Effect } from 'effect'
import { describe, expect, it } from 'vitest'
import { makeBfmClient } from '../src/index.ts'
import { json, mockFetch } from './mock-fetch.ts'

const clientOf = (fetch: typeof globalThis.fetch, extra?: { bearer?: string }) =>
  Effect.runPromise(makeBfmClient({ baseUrl: 'http://127.0.0.1:9/', fetch, ...extra }))

describe('requests', () => {
  it('health reads GET /v1/health and sends no query', async () => {
    const m = mockFetch(() => json({ ok: true }))
    const c = await clientOf(m.fetch)
    expect(await Effect.runPromise(c.health())).toEqual({ ok: true })
    expect(m.calls[0]?.url.pathname).toBe('/v1/health')
    expect(m.calls[0]?.url.search).toBe('')
    expect(m.calls[0]?.headers.get('authorization')).toBeNull()
  })

  it('sends the bearer token only when set', async () => {
    const m = mockFetch(() => json({ ok: true }))
    const c = await clientOf(m.fetch, { bearer: 'tok-1' })
    await Effect.runPromise(c.health())
    expect(m.calls[0]?.headers.get('authorization')).toBe('Bearer tok-1')
  })

  it('recalls.run posts the prompt and decodes the context', async () => {
    const m = mockFetch(() =>
      json({
        context: '- Use PostgreSQL.',
        truncated: false,
        includedMemories: [{ id: 'mem-1' }],
        omitted: [],
        telemetry: {
          tokensInjected: 5,
          filteredByThreshold: 1,
          filteredByWorkspace: 2,
          filteredByArchived: 0,
          filteredByBudget: 0,
        },
        settings: { budgetTokens: 4000, minRelevance: 0.42, strictWorkspace: true },
        memories: [{ id: 'mem-1', content: 'Use PostgreSQL.' }],
      }),
    )
    const c = await clientOf(m.fetch)
    const out = await Effect.runPromise(
      c.recalls.run({
        prompt: 'Which datastore?',
        trace: true,
        limit: 3,
        minRelevance: 0.35,
        includeArchived: true,
        includeCandidates: true,
        strictWorkspace: false,
        principal: 'person:alice',
      }),
    )
    expect(out.context).toBe('- Use PostgreSQL.')
    expect(out.memories?.[0]?.id).toBe('mem-1')
    expect(out.settings.minRelevance).toBe(0.42)
    expect(out.settings.strictWorkspace).toBe(true)
    expect(out.telemetry).toEqual({
      tokensInjected: 5,
      filteredByThreshold: 1,
      filteredByWorkspace: 2,
      filteredByArchived: 0,
      filteredByBudget: 0,
    })
    expect(m.calls[0]?.url.pathname).toBe('/v1/recalls')
    expect(m.calls[0]?.body).toEqual({
      prompt: 'Which datastore?',
      trace: true,
      limit: 3,
      minRelevance: 0.35,
      includeArchived: true,
      includeCandidates: true,
      strictWorkspace: false,
      principal: 'person:alice',
    })
  })
})
