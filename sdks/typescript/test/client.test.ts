import { Effect } from 'effect'
import { describe, expect, it } from 'vitest'
import { createClient, makeSuperalignedClient } from '../src/index.ts'
import { json, mockFetch } from './mock-fetch.ts'

const clientOf = (fetch: typeof globalThis.fetch, extra?: { bearer?: string; graph?: string }) =>
  Effect.runPromise(makeSuperalignedClient({ baseUrl: 'http://127.0.0.1:9/', fetch, ...extra }))

const recallPayload = {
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
}

const applyPayload = { revision: 2, idempotent_replay: false, results: [] }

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

  it('recall posts the prompt and decodes the context', async () => {
    const m = mockFetch(() => json(recallPayload))
    const c = await clientOf(m.fetch)
    const out = await Effect.runPromise(
      c.recall({
        prompt: 'Which database?',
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
      prompt: 'Which database?',
      trace: true,
      limit: 3,
      minRelevance: 0.35,
      includeArchived: true,
      includeCandidates: true,
      strictWorkspace: false,
      principal: 'person:alice',
    })
  })

  it('createClient exposes Promise-first elemental verbs and graph scoping', async () => {
    const replies = [
      json(applyPayload),
      json(recallPayload),
      json({ graph: 'work', revision: 2, hits: [] }),
      json({ graph: 'work', revision: 2, nodes: [] }),
      json(applyPayload),
      json(applyPayload),
      json(applyPayload),
      json({ id: 'mem-1', erased: true }),
      json(applyPayload),
      json(applyPayload),
      json(applyPayload),
      json({
        graph: 'work',
        revision: 2,
        as_of: '2026-12-10T00:00:00Z',
        hits: [],
        telemetry: {
          deepest_hop: 0,
          exhausted: true,
          nodes_visited: 1,
          edges_walked: 0,
          skipped_by_max_nodes: 0,
          capped_by_max_nodes: 0,
          stopped_by_max_edges: false,
          culled_by_score: [],
          evicted_by_beam: [],
        },
      }),
    ]
    let i = 0
    const m = mockFetch(() => replies[i++] ?? json(applyPayload))
    const base = createClient({ baseUrl: 'http://127.0.0.1:9/', fetch: m.fetch })
    const c = base.graph('work')

    await c.remember({
      content: 'Use PostgreSQL 18.',
      type: 'decision',
      about: 'service:api',
      workspace: 'backend',
      relations: [{ type: 'depends_on', target: 'ent-1' }],
      ifAbsent: true,
      idempotencyKey: 'k-rem',
    })
    await c.recall('Which database?')
    await c.search('PostgreSQL')
    await c.list({ about: 'service:api', workspace: 'backend', limit: 10 })
    await c.update('mem-1', { attrs: { owner: 'platform' }, confirm: true })
    await c.correct('mem-1', { content: 'Use PostgreSQL 18 with replicas.', reason: 'scaled' })
    await c.retract('mem-1', { cause: 'direct', reason: 'outdated' })
    await c.forget('mem-1')
    await c.link({ from: 'mem-1', type: 'supports', to: 'mem-2' })
    await c.createEntity({ type: 'service', name: 'billing-api', attrs: { owner: 'platform' } })
    await c.closeEntity('ent-1')
    await c.neighbors('mem-1')

    expect(m.calls[0]?.url.pathname).toBe('/v1/graphs/work/apply')
    expect(m.calls[0]?.body).toMatchObject({
      idempotency_key: 'k-rem',
      operations: [
        {
          op: 'write',
          ref_id: 'm1',
          content: 'Use PostgreSQL 18.',
          category: 'decision',
          entity_ref: 'service:api',
          workspace: 'backend',
          condition: 'if_absent_by_hash',
        },
        { op: 'add_edge', type: 'depends_on', from: 'm1', to: 'ent-1' },
      ],
    })
    expect(m.calls[1]?.url.pathname).toBe('/v1/graphs/work/recalls')
    expect(m.calls[2]?.url.pathname).toBe('/v1/graphs/work/search/lexical')
    expect(m.calls[3]?.url.pathname).toBe('/v1/graphs/work/query')
    expect(m.calls[3]?.body).toEqual({
      limit: 10,
      where: { entityRef: 'service:api', workspace: 'backend' },
    })
    expect(m.calls[4]?.body).toMatchObject({
      operations: [
        { op: 'update_attributes', target_id: 'mem-1', patch: { owner: 'platform' } },
        { op: 'update_lifecycle', target_id: 'mem-1', confirm: true },
      ],
    })
    expect(m.calls[5]?.body).toMatchObject({
      operations: [
        {
          op: 'write',
          ref_id: 'c1',
          content: 'Use PostgreSQL 18 with replicas.',
          category: 'correction',
          supersedes: ['mem-1'],
          supersession_cause: 'correction',
          retraction_reason: 'scaled',
        },
        { op: 'add_edge', type: 'corrects', from: 'c1', to: 'mem-1' },
      ],
    })
    expect(m.calls[6]?.body).toMatchObject({
      operations: [{ op: 'retract', target_id: 'mem-1', cause: 'direct', reason: 'outdated' }],
    })
    expect(m.calls[7]?.method).toBe('DELETE')
    expect(m.calls[7]?.url.pathname).toBe('/v1/graphs/work/nodes/mem-1')
    expect(m.calls[8]?.body).toMatchObject({
      operations: [{ op: 'add_edge', type: 'supports', from: 'mem-1', to: 'mem-2' }],
    })
    expect(m.calls[9]?.body).toMatchObject({
      operations: [
        {
          op: 'add_node',
          ref_id: 'e1',
          type: 'service',
          properties: { owner: 'platform', name: 'billing-api' },
        },
      ],
    })
    expect(m.calls[10]?.body).toMatchObject({
      operations: [{ op: 'close_node', id: 'ent-1' }],
    })
    expect(m.calls[11]?.url.pathname).toBe('/v1/graphs/work/traverse')
    expect(m.calls[11]?.body).toEqual({ seeds: ['mem-1'] })
  })

  it('remember states a procedure and keeps an origin or status that is given', async () => {
    const m = mockFetch(() => json(applyPayload))
    const c = createClient({ baseUrl: 'http://127.0.0.1:9/', fetch: m.fetch })
    await c.remember({ content: 'Deploy with blue-green.', type: 'procedure' })
    await c.remember({ content: 'Retry twice.', type: 'procedure', origin: 'inferred' })
    await c.remember({ content: 'Retry thrice.', type: 'procedure', status: 'candidate' })
    await c.remember('Use PostgreSQL 18.')
    const sent = m.calls.map(
      (call) => (call.body as { operations: { origin?: string }[] }).operations[0]?.origin,
    )
    expect(sent).toEqual(['explicit', 'inferred', undefined, undefined])
  })
})
