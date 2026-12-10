import { readdirSync, readFileSync } from 'node:fs'
import { createServer, type Server } from 'node:http'
import { afterAll, beforeAll, describe, expect, it, vi } from 'vitest'

const read = (path: string): string => readFileSync(new URL(path, import.meta.url), 'utf8')

const context = '## Relevant memories\n\n- Use PostgreSQL for the project datastore.'
let recallStatus = 200
let server: Server
let url = ''
const seen: string[] = []

beforeAll(async () => {
  server = createServer((req, res) => {
    seen.push(`${req.method} ${req.url}`)
    req.resume()
    req.on('end', () => {
      res.setHeader('content-type', 'application/json')
      if (req.url === '/v1/graphs/default/apply') {
        res.end(JSON.stringify({ revision: 1, idempotent_replay: false, results: [] }))
        return
      }
      if (recallStatus !== 200) {
        res.statusCode = recallStatus
        res.end(JSON.stringify({ error: { code: 'unavailable', message: 'down' } }))
        return
      }
      res.end(
        JSON.stringify({
          context,
          truncated: false,
          includedMemories: [{ id: 'mem-1' }],
          omitted: [],
          settings: {},
        }),
      )
    })
  })
  await new Promise<void>((resolve) => server.listen(0, '127.0.0.1', resolve))
  const addr = server.address()
  url = `http://127.0.0.1:${typeof addr === 'object' && addr !== null ? addr.port : 0}`
})

afterAll(() => {
  server.close()
})

const run = async (name: string): Promise<string[]> => {
  vi.resetModules()
  vi.stubEnv('SUPERALIGNED_URL', url)
  const out: string[] = []
  const log = vi.spyOn(console, 'log').mockImplementation((line: unknown) => {
    out.push(String(line))
  })
  try {
    await import(`../examples/${name}.ts`)
  } finally {
    log.mockRestore()
    vi.unstubAllEnvs()
  }
  return out
}

describe('examples', () => {
  it('recall writes a memory and prints the recalled context', async () => {
    recallStatus = 200
    seen.length = 0
    expect(await run('recall')).toEqual([context])
    expect(seen).toEqual(['POST /v1/graphs/default/apply', 'POST /v1/recalls'])
  })

  it('recall-promise does the same without Effect', async () => {
    recallStatus = 200
    expect(await run('recall-promise')).toEqual([context])
  })

  it('failures prints the context, and carries on when recall is unavailable', async () => {
    recallStatus = 200
    expect(await run('failures')).toEqual([context])
    recallStatus = 503
    expect(await run('failures')).toEqual(['recall is unavailable, continuing without it'])
  })

  it('aclp serves input.submitted recall through @superaligned/aclp', async () => {
    recallStatus = 200
    expect(await run('aclp')).toEqual([context])
  })
})

describe('README', () => {
  const readme = read('../README.md')
  const fences = [...readme.matchAll(/```(\w*)\n([\s\S]*?)```/g)].map((m) => ({
    lang: m[1],
    code: m[2] ?? '',
  }))
  const examples = readdirSync(new URL('../examples/', import.meta.url)).filter((f) =>
    f.endsWith('.ts'),
  )

  it('has only TypeScript fences, and each one is an example file', () => {
    expect(fences.length).toBeGreaterThan(0)
    for (const f of fences) {
      expect(f.lang).toBe('ts')
      expect(examples.some((e) => read(`../examples/${e}`).trim() === f.code.trim())).toBe(true)
    }
  })

  it('shows every example', () => {
    for (const e of examples) {
      expect(
        fences.some((f) => f.code.trim() === read(`../examples/${e}`).trim()),
        e,
      ).toBe(true)
    }
  })
})
