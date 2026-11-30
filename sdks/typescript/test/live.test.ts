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
    const cfg = join(dir, 'bfm.toml')
    writeFileSync(
      cfg,
      `data_dir = "${join(dir, 'data')}"\nlisten_port = ${port}\ndatabase_url = "${db}${db?.includes('?') ? '&' : '?'}schema=live_ts_${process.pid}_${port}"\nembedding_driver = "none"\n`,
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

  it('writes a memory, recalls it and links a second one to it', async () => {
    const run = Effect.runPromise
    expect((await run(client.health())).ok).toBe(true)

    const batch = {
      idempotency_key: 'live-k1',
      operations: [
        { op: 'write', content: 'Use PostgreSQL for the project datastore.', category: 'decision' },
      ],
    }
    const written = await run(client.graphs.mutate('default', batch))
    expect(written.idempotent_replay).toBe(false)
    const id = String(written.results[0]?.id ?? '')
    expect(id).not.toBe('')
    expect((await run(client.graphs.mutate('default', batch))).idempotent_replay).toBe(true)

    const recall = await run(
      client.recalls.run({ prompt: 'Which datastore do we use?', withMemories: true, trace: true }),
    )
    expect(recall.includedMemories.map((m) => m.id)).toContain(id)
    expect(recall.context).toContain('PostgreSQL')
    expect(recall.memories?.some((m) => m.content.includes('PostgreSQL'))).toBe(true)

    const linked = await run(
      client.graphs.mutate('default', {
        operations: [
          {
            op: 'write',
            content: 'PostgreSQL was chosen for its JSON support.',
            category: 'fact',
            sources: [{ kind: 'doc', id: 'adr-7', quote: 'jsonb settled it' }],
            links: [{ kind: 'supports', targetId: id, weight: 0.5 }],
          },
        ],
      }),
    )
    expect(String(linked.results[0]?.id ?? '')).not.toBe('')

    const gone = await run(Effect.flip(client.graphs.nodes.get('default', 'mem-missing')))
    expect(gone._tag).toBe('NotFound')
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

    expect(memId).not.toBe('')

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
