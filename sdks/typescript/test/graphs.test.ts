import { Effect } from 'effect'
import { describe, expect, it } from 'vitest'
import { makeBfmClient } from '../src/index.ts'
import { json, mockFetch } from './mock-fetch.ts'

const clientOf = (
  fetch: typeof globalThis.fetch,
  extra?: { bearer?: string; onBehalfOf?: string },
) => Effect.runPromise(makeBfmClient({ baseUrl: 'http://127.0.0.1:9/', fetch, ...extra }))

describe('BFM-On-Behalf-Of header', () => {
  it('sends BFM-On-Behalf-Of from client options and allows per-call override', async () => {
    const m = mockFetch(() => json({ ok: true }))
    const plain = await clientOf(m.fetch)
    await Effect.runPromise(plain.health())
    await Effect.runPromise(plain.health({ onBehalfOf: 'tok-alice' }))

    const delegated = await clientOf(m.fetch, { bearer: 'tok-worker', onBehalfOf: 'tok-default' })
    await Effect.runPromise(delegated.health())
    await Effect.runPromise(delegated.health({ onBehalfOf: 'tok-override' }))

    expect(m.calls[0]?.headers.get('bfm-on-behalf-of')).toBeNull()
    expect(m.calls[1]?.headers.get('bfm-on-behalf-of')).toBe('tok-alice')
    expect(m.calls[2]?.headers.get('bfm-on-behalf-of')).toBe('tok-default')
    expect(m.calls[3]?.headers.get('bfm-on-behalf-of')).toBe('tok-override')
  })
})

describe('graphs API', () => {
  it('covers catalog CRUD routes and status codes', async () => {
    const info = {
      name: 'team',
      ontology: { mode: 'pinned', graph: 'onto', revision: 1 },
      revision: 0,
    }
    const m = mockFetch((s) => {
      if (s.method === 'GET' && s.url.pathname === '/v1/graphs') {
        return json({ graphs: [info] })
      }
      if (s.method === 'POST' && s.url.pathname === '/v1/graphs') {
        return json(info, { status: 201 })
      }
      if (s.method === 'DELETE') {
        return json({ name: 'team', deleted: true })
      }
      return json(info)
    })
    const c = await clientOf(m.fetch)

    expect((await Effect.runPromise(c.graphs.list())).graphs).toHaveLength(1)
    expect(
      (
        await Effect.runPromise(
          c.graphs.create({ name: 'team', ontology: { graph: 'onto', revision: 1 } }),
        )
      ).ontology.mode,
    ).toBe('pinned')
    expect((await Effect.runPromise(c.graphs.get('team/a'))).name).toBe('team')
    expect((await Effect.runPromise(c.graphs.delete('team'))).deleted).toBe(true)

    expect(m.calls[1]?.body).toEqual({ name: 'team', ontology: { graph: 'onto', revision: 1 } })
    expect(m.calls[2]?.url.pathname).toBe('/v1/graphs/team%2Fa')
  })

  it('covers nodes, edges, mutate, vectors, search, and query with as_of and revision', async () => {
    const node = { id: 'n1', type: 'person', properties: { name: 'Ada' }, provenance: {} }
    const edge = { id: 'e1', type: 'knows', from: 'n1', to: 'n2', properties: {}, provenance: {} }
    const hit = { id: 'n1', type: 'person', score: 0.9, lexical_rank: 1, vector_rank: 1, node }

    const m = mockFetch((s) => {
      const p = s.url.pathname
      if (p.endsWith('/nodes')) {
        return json({ graph: 'g', revision: 2, nodes: [node] })
      }
      if (p.endsWith('/nodes/n%2F1') && s.method === 'GET') {
        return json(node)
      }
      if (p.endsWith('/nodes/n1') && s.method === 'DELETE') {
        return json({ id: 'n1', erased: true })
      }
      if (p.endsWith('/edges')) {
        return json({ graph: 'g', revision: 2, edges: [edge] })
      }
      if (p.endsWith('/edges/e1')) {
        return json(edge)
      }
      if (p.endsWith('/mutate')) {
        return json({
          revision: 2,
          idempotent_replay: false,
          results: [{ kind: 'node_added', id: 'n1' }],
        })
      }
      if (p.endsWith('/vectors')) {
        return json({ id: 'n1', space: 'v1', dimensions: 3 })
      }
      if (p.endsWith('/vectors/search')) {
        return json({ graph: 'g', revision: 2, space: 'v1', hits: [hit], degraded: false })
      }
      if (p.endsWith('/search/lexical') || p.endsWith('/search/hybrid')) {
        return json({ graph: 'g', revision: 2, hits: [hit], degraded: false })
      }
      return json({ graph: 'g', revision: 2, nodes: [node] })
    })
    const c = await clientOf(m.fetch)

    await Effect.runPromise(
      c.graphs.nodes.list('g', {
        type: 'person',
        revision: 2,
        as_of: '2026-11-27T10:00:00Z',
        limit: 10,
      }),
    )
    await Effect.runPromise(
      c.graphs.nodes.get('g', 'n/1', { revision: 2, as_of: '2026-11-27T10:00:00Z' }),
    )
    expect((await Effect.runPromise(c.graphs.nodes.erase('g', 'n1'))).erased).toBe(true)
    await Effect.runPromise(
      c.graphs.edges.list('g', {
        type: 'knows',
        from: 'n1',
        to: 'n2',
        revision: 2,
        as_of: '2026-11-27T10:00:00Z',
        limit: 5,
      }),
    )
    await Effect.runPromise(
      c.graphs.edges.get('g', 'e1', { revision: 2, as_of: '2026-11-27T10:00:00Z' }),
    )
    const mut = await Effect.runPromise(
      c.graphs.mutate('g', {
        idempotency_key: 'k1',
        operations: [{ op: 'add_node', type: 'person', properties: { name: 'Ada' } }],
      }),
    )
    expect(mut.revision).toBe(2)

    await Effect.runPromise(
      c.graphs.nodes.putVector('g', 'n1', {
        space: { id: 'v1', dimensions: 3 },
        vector: [1, 0, 0],
      }),
    )
    await Effect.runPromise(
      c.graphs.vectors.search('g', {
        space: 'v1',
        vector: [1, 0, 0],
        revision: 2,
        as_of: '2026-11-27T10:00:00Z',
        limit: 5,
      }),
    )
    await Effect.runPromise(c.graphs.search.lexical('g', { text: 'Ada', revision: 2, limit: 5 }))
    await Effect.runPromise(
      c.graphs.search.hybrid('g', {
        text: 'Ada',
        space: 'v1',
        vector: [1, 0, 0],
        weights: { lexical: 0.5, vector: 0.5 },
        limit: 5,
      }),
    )
    await Effect.runPromise(
      c.graphs.query('g', {
        type: 'person',
        where: { name: 'Ada' },
        order_by: 'name',
        order: 'asc',
        revision: 2,
        as_of: '2026-11-27T10:00:00Z',
        limit: 10,
      }),
    )

    expect(m.calls[0]?.url.searchParams.get('as_of')).toBe('2026-11-27T10:00:00Z')
    expect(m.calls[0]?.url.searchParams.get('revision')).toBe('2')
    expect(m.calls[1]?.url.pathname).toBe('/v1/graphs/g/nodes/n%2F1')
    expect(m.calls[6]?.method).toBe('PUT')
  })

  it('covers ontology, projections, aliases, sourceTurns, recurrence, corrections, snapshot, and algorithms', async () => {
    const proj = {
      name: 'people',
      version: 1,
      definition: { node_types: ['person'], edge_types: { knows: 1.5 }, temporal: { kind: 'any' } },
      created_at: '2026-11-27T10:00:00Z',
    }
    const turn = {
      id: 't1',
      namespace: 'g',
      sessionKey: 's1',
      pos: 0,
      role: 'user',
      at: '2026-11-27T10:00:00Z',
      text: 'hi',
    }
    const m = mockFetch((s) => {
      const p = s.url.pathname
      if (p.endsWith('/ontology') && s.url.searchParams.get('format') === 'toml') {
        return new Response('name = "onto"\n', {
          status: 200,
          headers: { 'content-type': 'application/toml' },
        })
      }
      if (p.endsWith('/ontology')) {
        return json({ name: 'onto', node_types: [], edge_types: [] })
      }
      if (p.endsWith('/ontology/import')) {
        return json({ graph: 'onto', revision: 1, node_types: 1, edge_types: 1 })
      }
      if (p.endsWith('/projections')) {
        return json({ graph: 'g', projections: [proj] })
      }
      if (p.endsWith('/projections/people') && s.method === 'PUT') {
        return json(proj, { status: 201 })
      }
      if (p.endsWith('/projections/people') && s.method === 'DELETE') {
        return json({ name: 'people', deleted: true })
      }
      if (p.endsWith('/projections/people')) {
        return json(proj)
      }
      if (p.endsWith('/projections/people/versions')) {
        return json({ name: 'people', versions: [proj] })
      }
      if (p.endsWith('/projections/people/resolve')) {
        return json({
          graph: 'g',
          projection: 'people',
          version: 1,
          revision: 2,
          digest: 'd1',
          nodes: [{ id: 'n1', type: 'person' }],
          edges: [{ id: 'e1', type: 'knows', from: 'n1', to: 'n2', weight: 1.5 }],
        })
      }
      if (p.endsWith('/aliases') && s.method === 'GET') {
        return json({ graph: 'g', entries: [] })
      }
      if (p.endsWith('/aliases')) {
        return json({
          graph: 'g',
          committed: 1,
          entries: [{ from: 'a', to: 'b', verdict: 'same', at: '2026-11-27T10:00:00Z' }],
        })
      }
      if (p.endsWith('/source-turns') && s.method === 'POST') {
        return json({ graph: 'g', stored: true, duplicate: false, filtered: false, turn })
      }
      if (p.endsWith('/source-turns')) {
        return json({ graph: 'g', turns: [turn], missing: [] })
      }
      if (p.endsWith('/source-turns/t1')) {
        return json(turn)
      }
      if (p.endsWith('/recurrence')) {
        return json({ id: 'm1', recurrence: { count: 2, firstSeen: '2026-11-27T09:00:00Z' } })
      }
      if (p.endsWith('/corrections/candidates')) {
        return json({
          graph: 'g',
          degraded: false,
          candidates: [{ id: 'm1', score: 0.8, locator: 'l', content: 'c', frontmatter: {} }],
        })
      }
      if (p.endsWith('/extraction/snapshot')) {
        return json({
          graph: 'g',
          revision: 2,
          asOf: '2026-11-27T10:00:00Z',
          asOfMs: 1795773600000,
          corpus: [],
          entities: [],
          aliases: [],
        })
      }
      if (p.endsWith('/traverse')) {
        return json({
          graph: 'g',
          revision: 2,
          as_of: '2026-11-27T10:00:00Z',
          hits: [{ id: 'n1', score: 1, hops: 0 }],
          telemetry: {
            deepest_hop: 0,
            exhausted: true,
            nodes_visited: 1,
            edges_walked: 0,
            skipped_by_max_nodes: 0,
            capped_by_max_nodes: 0,
            stopped_by_max_edges: false,
            culled_by_score: [0],
            evicted_by_beam: [0],
          },
        })
      }
      if (p.endsWith('/paths')) {
        return json({
          graph: 'g',
          revision: 2,
          as_of: '2026-11-27T10:00:00Z',
          found: true,
          path: { nodes: ['n1', 'n2'], via: ['knows'], hops: 1, score: 0.9 },
        })
      }
      return json({
        graph: 'g',
        revision: 2,
        as_of: '2026-11-27T10:00:00Z',
        iterations: 5,
        converged: true,
        scores: [{ id: 'n1', score: 1 }],
      })
    })
    const c = await clientOf(m.fetch)

    expect((await Effect.runPromise(c.graphs.ontology.export('onto', { revision: 1 }))).name).toBe(
      'onto',
    )
    expect(
      await Effect.runPromise(c.graphs.ontology.export('onto', { format: 'toml', revision: 1 })),
    ).toBe('name = "onto"\n')
    expect(await Effect.runPromise(c.graphs.ontology.exportToml('onto'))).toBe('name = "onto"\n')
    expect(
      (
        await Effect.runPromise(
          c.graphs.ontology.import('onto', { format: 'toml', payload: 'name = "onto"' }),
        )
      ).node_types,
    ).toBe(1)

    expect((await Effect.runPromise(c.graphs.projections.list('g'))).projections).toHaveLength(1)
    expect(
      (
        await Effect.runPromise(
          c.graphs.projections.put('g', 'people', {
            definition: {
              node_types: ['person'],
              edge_types: { knows: 1.5 },
              temporal: { kind: 'any' },
            },
          }),
        )
      ).version,
    ).toBe(1)
    expect(
      (await Effect.runPromise(c.graphs.projections.get('g', 'people', { version: 1 }))).name,
    ).toBe('people')
    expect((await Effect.runPromise(c.graphs.projections.delete('g', 'people'))).deleted).toBe(true)
    expect(
      (await Effect.runPromise(c.graphs.projections.versions('g', 'people'))).versions,
    ).toHaveLength(1)
    expect(
      (
        await Effect.runPromise(
          c.graphs.projections.resolve('g', 'people', { version: 1, revision: 2 }),
        )
      ).digest,
    ).toBe('d1')

    expect((await Effect.runPromise(c.graphs.aliases.list('g'))).entries).toHaveLength(0)
    expect(
      (
        await Effect.runPromise(
          c.graphs.aliases.commit('g', { entries: [{ from: 'a', to: 'b', verdict: 'same' }] }),
        )
      ).committed,
    ).toBe(1)

    expect(
      (
        await Effect.runPromise(
          c.graphs.sourceTurns.record('g', {
            observation_id: 'obs-1',
            session_key: 's1',
            role: 'user',
            text: 'hi',
          }),
        )
      ).stored,
    ).toBe(true)
    await Effect.runPromise(
      c.graphs.sourceTurns.list('g', { ids: ['t1', 't2'], session_key: 's1', limit: 5 }),
    )
    expect(m.calls.at(-1)?.url.searchParams.get('ids')).toBe('t1,t2')
    expect((await Effect.runPromise(c.graphs.sourceTurns.get('g', 't1'))).sessionKey).toBe('s1')

    expect(
      (await Effect.runPromise(c.graphs.nodes.bumpRecurrence('g', 'm1'))).recurrence.count,
    ).toBe(2)
    expect(
      (
        await Effect.runPromise(
          c.graphs.corrections.candidates('g', { query: 'hi', sessions: ['s1'], limit: 5 }),
        )
      ).candidates,
    ).toHaveLength(1)
    expect(
      (await Effect.runPromise(c.graphs.extraction.snapshot('g', { include_superseded: false })))
        .asOf,
    ).toBe('2026-11-27T10:00:00Z')

    expect(
      (await Effect.runPromise(c.graphs.traverse('g', { seeds: ['n1'], revision: 2 }))).hits,
    ).toHaveLength(1)
    expect(
      (await Effect.runPromise(c.graphs.paths('g', { from: 'n1', to: 'n2', revision: 2 }))).found,
    ).toBe(true)
    expect(
      (
        await Effect.runPromise(
          c.graphs.pagerank('g', { seeds: [{ id: 'n1', score: 1 }], revision: 2 }),
        )
      ).converged,
    ).toBe(true)
  })
})
