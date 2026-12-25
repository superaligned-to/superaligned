import { Effect } from 'effect'
import { describe, expect, it } from 'vitest'
import { makeSuperalignedClient } from '../src/index.ts'
import { json, mockFetch } from './mock-fetch.ts'

const clientOf = (
  fetch: typeof globalThis.fetch,
  extra?: { bearer?: string; onBehalfOf?: string },
) => Effect.runPromise(makeSuperalignedClient({ baseUrl: 'http://127.0.0.1:9/', fetch, ...extra }))

describe('Superaligned-On-Behalf-Of header', () => {
  it('sends Superaligned-On-Behalf-Of from client options and allows per-call override', async () => {
    const m = mockFetch(() => json({ ok: true }))
    const plain = await clientOf(m.fetch)
    await Effect.runPromise(plain.health())
    await Effect.runPromise(plain.health({ onBehalfOf: 'tok-alice' }))

    const delegated = await clientOf(m.fetch, { bearer: 'tok-worker', onBehalfOf: 'tok-default' })
    await Effect.runPromise(delegated.health())
    await Effect.runPromise(delegated.health({ onBehalfOf: 'tok-override' }))

    expect(m.calls[0]?.headers.get('superaligned-on-behalf-of')).toBeNull()
    expect(m.calls[1]?.headers.get('superaligned-on-behalf-of')).toBe('tok-alice')
    expect(m.calls[2]?.headers.get('superaligned-on-behalf-of')).toBe('tok-default')
    expect(m.calls[3]?.headers.get('superaligned-on-behalf-of')).toBe('tok-override')
  })
})

describe('graphs API', () => {
  it('covers catalog CRUD routes and status codes', async () => {
    const info = {
      name: 'team',
      schema: { mode: 'pinned', graph: 'onto', revision: 1 },
      ontology: { mode: 'pinned', graph: 'onto', revision: 1 },
      is_default: false,
      revision: 0,
    }
    const updatedInfo = {
      name: 'work',
      schema: { mode: 'pinned', graph: 'onto', revision: 1 },
      ontology: { mode: 'pinned', graph: 'onto', revision: 1 },
      is_default: true,
      revision: 0,
    }
    const m = mockFetch((s) => {
      if (s.method === 'GET' && s.url.pathname === '/v1/graphs') {
        return json({ graphs: [info] })
      }
      if (s.method === 'POST' && s.url.pathname === '/v1/graphs') {
        return json(info, { status: 201 })
      }
      if (s.method === 'PATCH') {
        return json(updatedInfo)
      }
      if (s.method === 'DELETE') {
        return json({ name: 'work', deleted: true })
      }
      return json(info)
    })
    const c = await clientOf(m.fetch)

    expect((await Effect.runPromise(c.graphs.list())).graphs).toHaveLength(1)
    expect(
      (
        await Effect.runPromise(
          c.graphs.create({ name: 'team', schema: { graph: 'onto', revision: 1 } }),
        )
      ).schema.mode,
    ).toBe('pinned')
    expect((await Effect.runPromise(c.graphs.get('team/a'))).name).toBe('team')
    const patched = await Effect.runPromise(
      c.graphs.update('team', { name: 'work', is_default: true }),
    )
    expect(patched.name).toBe('work')
    expect(patched.is_default).toBe(true)
    expect((await Effect.runPromise(c.graphs.delete('work'))).deleted).toBe(true)

    expect(m.calls[1]?.body).toEqual({ name: 'team', schema: { graph: 'onto', revision: 1 } })
    expect(m.calls[2]?.url.pathname).toBe('/v1/graphs/team%2Fa')
    expect(m.calls[3]?.method).toBe('PATCH')
    expect(m.calls[3]?.body).toEqual({ name: 'work', is_default: true })
  })

  it('accepts profile and profile@rev schema strings and the old ontology name when creating graphs', async () => {
    const info = {
      name: 'team',
      schema: { mode: 'pinned', graph: 'founder', revision: 2 },
      ontology: { mode: 'pinned', graph: 'founder', revision: 2 },
      revision: 0,
    }
    const m = mockFetch(() => json(info, { status: 201 }))
    const c = await clientOf(m.fetch)

    await Effect.runPromise(c.graphs.create({ name: 'team-profile', schema: 'founder' }))
    await Effect.runPromise(c.graphs.create({ name: 'team-pinned', schema: 'onto_team@2' }))
    await Effect.runPromise(c.graphs.create({ name: 'team-old', ontology: 'founder' }))

    expect(m.calls[0]?.body).toEqual({ name: 'team-profile', schema: 'founder' })
    expect(m.calls[1]?.body).toEqual({ name: 'team-pinned', schema: 'onto_team@2' })
    expect(m.calls[2]?.body).toEqual({ name: 'team-old', ontology: 'founder' })
  })

  it('covers nodes, edges, apply, search, and query with as_of and revision', async () => {
    const node = { id: 'n1', type: 'person', properties: { name: 'Ada' }, provenance: {} }
    const edge = { id: 'e1', type: 'knows', from: 'n1', to: 'n2', properties: {}, provenance: {} }
    const hit = { id: 'n1', type: 'person', score: 0.9, lexical_rank: 1, node }

    const m = mockFetch((s) => {
      const p = s.url.pathname
      if (p.endsWith('/nodes')) {
        return json({ graph: 'g', revision: 2, nodes: [node], has_more: true, next_offset: 11 })
      }
      if (p.endsWith('/nodes/n%2F1') && s.method === 'GET') {
        return json(node)
      }
      if (p.endsWith('/nodes/n1') && s.method === 'DELETE') {
        return json({ id: 'n1', erased: true })
      }
      if (p.endsWith('/edges')) {
        return json({ graph: 'g', revision: 2, edges: [edge], has_more: false })
      }
      if (p.endsWith('/edges/e1')) {
        return json(edge)
      }
      if (p.endsWith('/apply')) {
        return json({
          revision: 2,
          idempotent_replay: false,
          results: [{ kind: 'node_added', id: 'n1' }],
        })
      }
      if (p.endsWith('/search/lexical')) {
        return json({ graph: 'g', revision: 2, hits: [hit], has_more: true, next_offset: 6 })
      }
      return json({ graph: 'g', revision: 2, nodes: [node], has_more: false })
    })
    const c = await clientOf(m.fetch)

    const nodesRes = await Effect.runPromise(
      c.graphs.nodes.list('g', {
        type: 'person',
        revision: 2,
        as_of: '2026-11-27T10:00:00Z',
        limit: 10,
        offset: 1,
      }),
    )
    expect(nodesRes.has_more).toBe(true)
    expect(nodesRes.next_offset).toBe(11)
    await Effect.runPromise(
      c.graphs.nodes.get('g', 'n/1', { revision: 2, as_of: '2026-11-27T10:00:00Z' }),
    )
    expect((await Effect.runPromise(c.graphs.nodes.erase('g', 'n1'))).erased).toBe(true)
    const edgesRes = await Effect.runPromise(
      c.graphs.edges.list('g', {
        type: 'knows',
        from: 'n1',
        to: 'n2',
        revision: 2,
        as_of: '2026-11-27T10:00:00Z',
        limit: 5,
        offset: 2,
      }),
    )
    expect(edgesRes.has_more).toBe(false)
    expect(edgesRes.next_offset).toBeUndefined()
    await Effect.runPromise(
      c.graphs.edges.get('g', 'e1', { revision: 2, as_of: '2026-11-27T10:00:00Z' }),
    )
    const mut = await Effect.runPromise(
      c.graphs.apply('g', {
        idempotency_key: 'k1',
        operations: [{ op: 'add_node', type: 'person', properties: { name: 'Ada' } }],
      }),
    )
    expect(mut.revision).toBe(2)

    const lexRes = await Effect.runPromise(
      c.graphs.search.lexical('g', { text: 'Ada', revision: 2, limit: 5, offset: 1 }),
    )
    expect(lexRes.has_more).toBe(true)
    expect(lexRes.next_offset).toBe(6)
    const queryRes = await Effect.runPromise(
      c.graphs.query('g', {
        type: 'person',
        where: { name: 'Ada' },
        order_by: 'name',
        order: 'asc',
        revision: 2,
        as_of: '2026-11-27T10:00:00Z',
        limit: 10,
        offset: 3,
      }),
    )
    expect(queryRes.has_more).toBe(false)

    expect(m.calls[0]?.url.searchParams.get('as_of')).toBe('2026-11-27T10:00:00Z')
    expect(m.calls[0]?.url.searchParams.get('revision')).toBe('2')
    expect(m.calls[0]?.url.searchParams.get('offset')).toBe('1')
    expect(m.calls[1]?.url.pathname).toBe('/v1/graphs/g/nodes/n%2F1')
    expect(m.calls[3]?.url.searchParams.get('offset')).toBe('2')
    expect(m.calls[6]?.url.pathname).toBe('/v1/graphs/g/search/lexical')
    expect(m.calls[6]?.body).toEqual({ text: 'Ada', revision: 2, limit: 5, offset: 1 })
    expect(m.calls[7]?.body).toMatchObject({ limit: 10, offset: 3 })
  })

  it('covers schema and traverse, with the old ontology names as aliases', async () => {
    const m = mockFetch((s) => {
      const p = s.url.pathname
      if (p.endsWith('/schema') && s.method === 'PUT') {
        const body = s.body as { schema: string | { graph: string; revision?: number } }
        const binding =
          typeof body.schema === 'string'
            ? { mode: body.schema }
            : { mode: 'pinned', graph: body.schema.graph, revision: body.schema.revision }
        return json({ name: 'g', schema: binding, ontology: binding, revision: 2 })
      }
      if (p.endsWith('/schema')) {
        return json({ name: 'onto', node_types: [], edge_types: [] })
      }
      if (p.endsWith('/schema/import')) {
        return json({ graph: 'onto', revision: 1, node_types: 1, edge_types: 1 })
      }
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
    })
    const c = await clientOf(m.fetch)

    expect((await Effect.runPromise(c.graphs.schema.export('onto', { revision: 1 }))).name).toBe(
      'onto',
    )
    const bound = await Effect.runPromise(
      c.graphs.schema.bind('g/1', { schema: { graph: 'onto_team', revision: 2 } }),
    )
    expect(bound.schema).toEqual({ mode: 'pinned', graph: 'onto_team', revision: 2 })
    expect(m.calls[1]?.method).toBe('PUT')
    expect(m.calls[1]?.url.pathname).toBe('/v1/graphs/g%2F1/schema')
    expect(m.calls[1]?.body).toEqual({ schema: { graph: 'onto_team', revision: 2 } })

    const unbound = await Effect.runPromise(c.graphs.schema.bind('g', { schema: 'none' }))
    expect(unbound.schema.mode).toBe('none')
    expect(m.calls[2]?.body).toEqual({ schema: 'none' })

    expect(
      (
        await Effect.runPromise(
          c.graphs.schema.import('onto', { name: 'onto', node_types: [], edge_types: [] }),
        )
      ).node_types,
    ).toBe(1)

    const old = c.graphs.ontology
    expect((await Effect.runPromise(old.export('onto'))).name).toBe('onto')
    expect((await Effect.runPromise(old.bind('g', { ontology: 'none' }))).ontology.mode).toBe(
      'none',
    )
    expect(
      (await Effect.runPromise(old.import('onto', { node_types: [], edge_types: [] }))).revision,
    ).toBe(1)
    expect(m.calls.slice(4).map((s) => `${s.method} ${s.url.pathname}`)).toEqual([
      'GET /v1/graphs/onto/schema',
      'PUT /v1/graphs/g/schema',
      'POST /v1/graphs/onto/schema/import',
    ])
    expect(m.calls[5]?.body).toEqual({ schema: 'none' })

    expect(
      (await Effect.runPromise(c.graphs.traverse('g', { seeds: ['n1'], revision: 2 }))).hits,
    ).toHaveLength(1)
  })

  it('recalls inside a named graph', async () => {
    const m = mockFetch(() =>
      json({
        context: '## Relevant memories\n\n- Use PG18.',
        truncated: false,
        includedMemories: [{ id: 'mem-1' }],
        omitted: [],
        seedCount: 1,
        expandedCount: 0,
        settings: { limit: 5 },
        memories: [{ id: 'mem-1', content: 'Use PG18.' }],
      }),
    )
    const c = await clientOf(m.fetch)
    const res = await Effect.runPromise(
      c.graphs.recall('team/a', {
        prompt: 'Which datastore?',
        withMemories: true,
        limit: 5,
        principal: 'entity:person:alice',
        includeCandidates: true,
        minRelevance: 0.25,
        strictWorkspace: false,
      }),
    )
    expect(res.includedMemories[0]?.id).toBe('mem-1')
    expect(m.calls[0]?.method).toBe('POST')
    expect(m.calls[0]?.url.pathname).toBe('/v1/graphs/team%2Fa/recalls')
    expect(m.calls[0]?.body).toEqual({
      prompt: 'Which datastore?',
      withMemories: true,
      limit: 5,
      principal: 'entity:person:alice',
      includeCandidates: true,
      minRelevance: 0.25,
      strictWorkspace: false,
    })
  })

  it('fetches graph stats with encoded graph name', async () => {
    const m = mockFetch(() =>
      json({
        graph: 'team/a',
        revision: 42,
        schema: { mode: 'pinned', graph: 'ontology_default', revision: 3 },
        ontology: { mode: 'pinned', graph: 'ontology_default', revision: 3 },
        nodes: 105,
        edges: 340,
        untyped_nodes: 5,
        node_types: { '': 5, decision: 20, fact: 80 },
        edge_types: { about: 200, co_occurs: 140 },
      }),
    )
    const c = await clientOf(m.fetch)
    const res = await Effect.runPromise(c.graphs.stats('team/a'))
    expect(res.graph).toBe('team/a')
    expect(res.revision).toBe(42)
    expect(res.schema).toEqual({ mode: 'pinned', graph: 'ontology_default', revision: 3 })
    expect(res.nodes).toBe(105)
    expect(res.edges).toBe(340)
    expect(res.untyped_nodes).toBe(5)
    expect(res.node_types).toEqual({ '': 5, decision: 20, fact: 80 })
    expect(res.edge_types).toEqual({ about: 200, co_occurs: 140 })
    expect(m.calls[0]?.method).toBe('GET')
    expect(m.calls[0]?.url.pathname).toBe('/v1/graphs/team%2Fa/stats')
  })

  it('runs graph gc with encoded graph name and optional dry_run', async () => {
    let idx = 0
    const replies = [
      {
        graph: 'team/a',
        dry_run: true,
        revision: 42,
        orphan_turns_pruned: 12,
        co_occurs_edges_removed: 85,
        duplicate_nodes_merged: 3,
        prefixed_nodes_normalized: 1,
        edges_rewired: 7,
        edges_deduplicated: 2,
        memories_promoted: 4,
        empty_memories_closed: 9,
      },
      {
        graph: 'team/a',
        dry_run: false,
        revision: 43,
        orphan_turns_pruned: 0,
        co_occurs_edges_removed: 0,
        duplicate_nodes_merged: 0,
        prefixed_nodes_normalized: 0,
        edges_rewired: 0,
        edges_deduplicated: 0,
        memories_promoted: 0,
        empty_memories_closed: 0,
      },
    ]
    const m = mockFetch(() => json(replies[idx++] ?? replies[0]))
    const c = await clientOf(m.fetch)

    const preview = await Effect.runPromise(c.graphs.gc('team/a', { dry_run: true }))
    expect(preview.graph).toBe('team/a')
    expect(preview.dry_run).toBe(true)
    expect(preview.revision).toBe(42)
    expect(preview.orphan_turns_pruned).toBe(12)
    expect(preview.co_occurs_edges_removed).toBe(85)
    expect(preview.duplicate_nodes_merged).toBe(3)
    expect(preview.prefixed_nodes_normalized).toBe(1)
    expect(preview.edges_rewired).toBe(7)
    expect(preview.edges_deduplicated).toBe(2)
    expect(preview.memories_promoted).toBe(4)
    expect(preview.empty_memories_closed).toBe(9)

    const applied = await Effect.runPromise(c.graphs.gc('team/a'))
    expect(applied.dry_run).toBe(false)
    expect(applied.revision).toBe(43)
    expect(applied.memories_promoted).toBe(0)
    expect(applied.empty_memories_closed).toBe(0)

    expect(m.calls[0]?.method).toBe('POST')
    expect(m.calls[0]?.url.pathname).toBe('/v1/graphs/team%2Fa/gc')
    expect(m.calls[0]?.body).toEqual({ dry_run: true })
    expect(m.calls[1]?.method).toBe('POST')
    expect(m.calls[1]?.url.pathname).toBe('/v1/graphs/team%2Fa/gc')
    expect(m.calls[1]?.body).toEqual({})
  })

  it('defaults omitted memory hygiene gc counters for backward compatibility', async () => {
    const m = mockFetch(() =>
      json({
        graph: 'team/a',
        dry_run: false,
        revision: 44,
        orphan_turns_pruned: 1,
        co_occurs_edges_removed: 2,
        duplicate_nodes_merged: 0,
        prefixed_nodes_normalized: 0,
        edges_rewired: 0,
        edges_deduplicated: 0,
      }),
    )
    const c = await clientOf(m.fetch)
    const res = await Effect.runPromise(c.graphs.gc('team/a'))
    expect(res.memories_promoted).toBe(0)
    expect(res.empty_memories_closed).toBe(0)
  })
})
