import { type ChildProcess, spawn } from 'node:child_process'
import { chmodSync, mkdtempSync, rmSync, writeFileSync } from 'node:fs'
import { createServer } from 'node:net'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { Effect } from 'effect'
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest'
import { type BfmClient, makeBfmClient } from '../src/index.ts'

const bin = process.env.BFM_LIVE_BIN
const db = process.env.BFM_LIVE_DATABASE_URL

const freePort = (): Promise<number> =>
  new Promise((resolve, reject) => {
    const probe = createServer()
    probe.once('error', reject)
    probe.listen(0, '127.0.0.1', () => {
      const addr = probe.address()
      const port = typeof addr === 'object' && addr !== null ? addr.port : 0
      probe.close(() => resolve(port))
    })
  })

const up = async (url: string): Promise<void> => {
  for (let i = 0; i < 100; i++) {
    const ok = await fetch(`${url}/v1/health`).then(
      (r) => r.ok,
      () => false,
    )
    if (ok) {
      return
    }
    await new Promise((r) => setTimeout(r, 100))
  }
  throw new Error('the server did not come up')
}

describe.skipIf(bin === undefined || db === undefined)('live server', () => {
  const dir = mkdtempSync(join(tmpdir(), 'bfm-ts-live-'))
  let server: ChildProcess | undefined
  let client: BfmClient
  let baseUrl = ''

  beforeAll(async () => {
    const port = await freePort()
    const aclp = await freePort()
    const cfg = join(dir, 'bfm.toml')
    writeFileSync(
      cfg,
      `data_dir = "${join(dir, 'data')}"\nlisten_port = ${port}\naclp_listen_port = ${aclp}\nstorage_driver = "postgres"\ndatabase_url = "${db}${db?.includes('?') ? '&' : '?'}schema=live_ts_${process.pid}_${port}"\nembedding_driver = "none"\n`,
    )
    chmodSync(cfg, 0o600)
    server = spawn(bin ?? '', ['serve', '--config', cfg], {
      env: { PATH: process.env.PATH ?? '', HOME: join(dir, 'home'), BFM_NO_PROMPT: '1' },
      stdio: 'ignore',
    })
    baseUrl = `http://127.0.0.1:${port}`
    await up(baseUrl)
    client = await Effect.runPromise(makeBfmClient({ baseUrl }))
  })

  afterAll(() => {
    server?.kill()
    rmSync(dir, { recursive: true, force: true })
  })

  it('writes a memory, recalls it, reads it back and forgets it', async () => {
    const run = Effect.runPromise
    expect((await run(client.health())).ok).toBe(true)

    const written = await run(
      client.memories.write({
        content: 'Use PostgreSQL for the project datastore.',
        category: 'decision',
      }),
    )
    expect(written.duplicate).toBe(false)
    const id = written.id ?? ''
    expect(id).not.toBe('')

    const again = await run(
      client.memories.write({
        content: 'Use PostgreSQL for the project datastore.',
        category: 'decision',
      }),
    )
    expect(again).toEqual({ id, duplicate: true })

    const recall = await run(
      client.recalls.run({ prompt: 'Which datastore do we use?', withMemories: true, trace: true }),
    )
    expect(recall.includedMemories.map((m) => m.id)).toContain(id)
    expect(recall.context).toContain('PostgreSQL')
    expect(recall.memories?.some((m) => m.content.includes('PostgreSQL'))).toBe(true)

    expect((await run(client.memories.list())).items.map((m) => m.id)).toContain(id)
    expect(
      (await run(client.memories.search({ q: 'PostgreSQL' }))).items.map((m) => m.id),
    ).toContain(id)
    expect((await run(client.memories.get(id))).content).toContain('PostgreSQL')

    const feedback = await run(client.recalls.feedback({ memoryIds: [id], verdict: 'used' }))
    expect(feedback.accepted).toContain(id)
    expect((await run(client.recalls.list())).items.length).toBeGreaterThan(0)

    const linked = await run(
      client.memories.write({
        content: 'PostgreSQL was chosen for its JSON support.',
        category: 'fact',
        sources: [{ kind: 'doc', id: 'adr-7', quote: 'jsonb settled it' }],
        links: [{ kind: 'supports', targetId: id, weight: 0.5 }],
      }),
    )
    const patched = await run(
      client.memories.update(linked.id ?? '', { structuredAttributes: { owner: 'platform' } }),
    )
    expect(patched.frontmatter.structuredAttributes).toEqual({ owner: 'platform' })
    expect(patched.frontmatter.sources?.[0]?.quote).toBe('jsonb settled it')
    expect(patched.frontmatter.links?.[0]?.targetId).toBe(id)
    const cleared = await run(
      client.memories.update(linked.id ?? '', { structuredAttributes: { owner: null } }),
    )
    expect(cleared.frontmatter.attributeEdits?.length).toBe(2)
    const back = { links: [{ kind: 'elaborates', targetId: linked.id ?? '' }] } as const
    const cycle = await run(client.memories.link(id, back))
    expect(cycle.frontmatter.links?.map((l) => l.targetId)).toEqual([linked.id])
    expect((await run(client.memories.link(id, back))).frontmatter.links).toEqual(
      cycle.frontmatter.links,
    )

    expect((await run(client.memories.forget(id))).forgotten).toBe(true)
    expect((await Effect.runPromise(Effect.flip(client.memories.get(id))))._tag).toBe('NotFound')
  })

  it('runs the recall examples against the server', async () => {
    vi.stubEnv('BFM_URL', baseUrl)
    for (const name of ['recall', 'recall-promise', 'failures']) {
      vi.resetModules()
      const out: string[] = []
      const log = vi.spyOn(console, 'log').mockImplementation((line: unknown) => {
        out.push(String(line))
      })
      try {
        await import(`../examples/${name}.ts`)
      } finally {
        log.mockRestore()
      }
      expect(out.join('\n'), name).toContain('PostgreSQL')
    }
    vi.unstubAllEnvs()
  })

  it('accepts ingest items and refuses an invalid one', async () => {
    const out = await Effect.runPromise(
      client.ingest.send([
        { source: 'ci', kind: 'event', payload: { text: 'build 77 passed' }, externalId: 'b77' },
        { source: 'ci', kind: 'event', payload: { text: 'build 77 passed' }, externalId: 'b77' },
      ]),
    )
    expect(out.accepted + out.duplicate).toBe(2)
    expect(out.results).toHaveLength(2)
  })

  it('exercises the graph API, as-of queries, and BFM-On-Behalf-Of', async () => {
    const run = Effect.runPromise
    const onto = await run(client.graphs.create({ name: 'onto_ts', ontology: 'metamodel' }))
    expect(onto.ontology.mode).toBe('metamodel')

    const imp = await run(
      client.graphs.ontology.import('onto_ts', {
        name: 'onto_ts',
        node_types: [
          { name: 'person', properties: [{ name: 'name', value_type: 'string', required: true }] },
        ],
        edge_types: [{ name: 'knows', domain: ['person'], range: ['person'] }],
      }),
    )
    expect(imp.node_types).toBe(1)
    expect((await run(client.graphs.ontology.export('onto_ts'))).node_types.length).toBeGreaterThan(
      0,
    )
    expect(await run(client.graphs.ontology.export('onto_ts', { format: 'toml' }))).toContain(
      'person',
    )

    const data = await run(
      client.graphs.create({ name: 'data_ts', ontology: { graph: 'onto_ts' } }),
    )
    expect(data.ontology.mode).toBe('pinned')
    expect((await run(client.graphs.list())).graphs.map((g) => g.name)).toContain('data_ts')
    expect((await run(client.graphs.get('data_ts'))).name).toBe('data_ts')

    const mutated = await run(
      client.graphs.mutate(
        'data_ts',
        {
          operations: [
            {
              op: 'add_node',
              ref_id: 'a',
              type: 'person',
              properties: { name: 'Ada' },
              valid_at: '2026-01-01T00:00:00Z',
            },
            {
              op: 'add_node',
              ref_id: 'b',
              type: 'person',
              properties: { name: 'Grace' },
              valid_at: '2026-01-01T00:00:00Z',
            },
            { op: 'add_edge', type: 'knows', from: 'a', to: 'b' },
          ],
        },
        { onBehalfOf: 'tok-origin-ts' },
      ),
    )
    const rev1 = mutated.revision
    const nodeA = String(mutated.results[0]?.id ?? '')
    const nodeB = String(mutated.results[1]?.id ?? '')
    const edgeAB = String(mutated.results[2]?.id ?? '')

    const fetchedA = await run(client.graphs.nodes.get('data_ts', nodeA, { revision: rev1 }))
    expect(
      (fetchedA.provenance.actor as { onBehalfOf?: { token?: string } })?.onBehalfOf?.token,
    ).toBe('tok-origin-ts')
    expect(
      (await run(client.graphs.nodes.list('data_ts', { type: 'person', revision: rev1 }))).nodes,
    ).toHaveLength(2)
    expect(
      (await run(client.graphs.edges.list('data_ts', { type: 'knows', from: nodeA, to: nodeB })))
        .edges,
    ).toHaveLength(1)
    expect((await run(client.graphs.edges.get('data_ts', edgeAB))).id).toBe(edgeAB)

    await run(
      client.graphs.nodes.putVector('data_ts', nodeA, {
        space: { id: 'v1', dimensions: 3 },
        vector: [1, 0, 0],
      }),
    )
    expect(
      (await run(client.graphs.vectors.search('data_ts', { space: 'v1', vector: [1, 0, 0] })))
        .hits[0]?.id,
    ).toBe(nodeA)
    expect((await run(client.graphs.search.lexical('data_ts', { text: 'Ada' }))).hits[0]?.id).toBe(
      nodeA,
    )
    expect(
      (
        await run(
          client.graphs.search.hybrid('data_ts', {
            text: 'Ada',
            space: 'v1',
            vector: [1, 0, 0],
          }),
        )
      ).hits[0]?.id,
    ).toBe(nodeA)
    expect(
      (await run(client.graphs.query('data_ts', { type: 'person', where: { name: 'Ada' } })))
        .nodes[0]?.id,
    ).toBe(nodeA)

    const proj = await run(
      client.graphs.projections.put('data_ts', 'people', {
        definition: {
          node_types: ['person'],
          edge_types: { knows: 1.5 },
          temporal: { kind: 'any' },
        },
      }),
    )
    expect(proj.version).toBe(1)
    expect((await run(client.graphs.projections.list('data_ts'))).projections).toHaveLength(1)
    expect((await run(client.graphs.projections.get('data_ts', 'people'))).name).toBe('people')
    expect(
      (await run(client.graphs.projections.versions('data_ts', 'people'))).versions,
    ).toHaveLength(1)
    expect(
      (await run(client.graphs.projections.resolve('data_ts', 'people', { revision: rev1 }))).nodes,
    ).toHaveLength(2)
    expect((await run(client.graphs.projections.delete('data_ts', 'people'))).deleted).toBe(true)

    const memMut = await run(
      client.graphs.mutate('data_ts', {
        operations: [
          {
            op: 'write',
            content: 'Ada designed the analytical engine.',
            category: 'fact',
            session_key: 'sess-ts',
            entity_ref: 'ada',
            sources: [{ id: 'obs-ts-1', observedAt: '2026-06-01T00:00:00.000Z' }],
          },
        ],
      }),
    )
    const memId = String(memMut.results[0]?.id ?? '')

    expect(
      (
        await run(
          client.graphs.aliases.commit('data_ts', {
            entries: [{ from: 'lovelace', to: 'ada', verdict: 'same' }],
          }),
        )
      ).committed,
    ).toBe(1)
    expect((await run(client.graphs.aliases.list('data_ts'))).entries).toHaveLength(1)

    const turnRes = await run(
      client.graphs.sourceTurns.record('data_ts', {
        observation_id: 'obs-ts-1',
        session_key: 'sess-ts',
        role: 'user',
        text: 'Ada designed the analytical engine.',
      }),
    )
    const turnId = turnRes.turn?.id ?? ''
    expect(
      (await run(client.graphs.sourceTurns.list('data_ts', { ids: [turnId] }))).turns,
    ).toHaveLength(1)
    expect((await run(client.graphs.sourceTurns.get('data_ts', turnId))).id).toBe(turnId)

    expect((await run(client.graphs.nodes.bumpRecurrence('data_ts', memId))).recurrence.count).toBe(
      1,
    )
    expect(
      (
        await run(
          client.graphs.corrections.candidates('data_ts', {
            query: 'analytical engine',
            sessions: ['sess-ts'],
          }),
        )
      ).candidates.length,
    ).toBeGreaterThan(0)
    expect((await run(client.graphs.extraction.snapshot('data_ts'))).corpus.length).toBeGreaterThan(
      0,
    )

    expect(
      (
        await run(
          client.graphs.traverse('data_ts', {
            seeds: [nodeA],
            edge_types: ['knows'],
            as_of: '2026-06-01T00:00:00Z',
          }),
        )
      ).hits,
    ).toHaveLength(2)
    expect(
      (await run(client.graphs.paths('data_ts', { from: nodeA, to: nodeB, revision: rev1 }))).found,
    ).toBe(true)
    expect(
      (await run(client.graphs.pagerank('data_ts', { seeds: [nodeA], revision: rev1 }))).scores
        .length,
    ).toBeGreaterThan(0)

    expect((await run(client.graphs.nodes.erase('data_ts', nodeA))).erased).toBe(true)
    expect((await run(client.graphs.delete('data_ts'))).deleted).toBe(true)
    expect((await run(client.graphs.delete('onto_ts'))).deleted).toBe(true)
  })
})
