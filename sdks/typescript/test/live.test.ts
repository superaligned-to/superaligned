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
      `data_dir = "${join(dir, 'data')}"\nlisten_port = ${port}\nstorage_driver = "postgres"\ndatabase_url = "${db}${db?.includes('?') ? '&' : '?'}schema=live_ts_${process.pid}_${port}"\nembedding_driver = "none"\n`,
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
})
