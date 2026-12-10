import { execFileSync } from 'node:child_process'
import { mkdirSync, mkdtempSync, readdirSync, rmSync, writeFileSync } from 'node:fs'
import { tmpdir } from 'node:os'
import { join } from 'node:path'
import { afterAll, describe, expect, it } from 'vitest'

const root = new URL('..', import.meta.url).pathname
const work = mkdtempSync(join(tmpdir(), 'bfm-ts-pack-'))

afterAll(() => rmSync(work, { recursive: true, force: true }))

const run = (cwd: string, cmd: string, args: readonly string[]): string =>
  execFileSync(cmd, [...args], { cwd, encoding: 'utf8', env: { ...process.env, CI: '1' } })

describe('packed package', () => {
  it('installs in a clean consumer and every export imports', () => {
    const out = join(work, 'pack')
    mkdirSync(out)
    run(root, 'pnpm', ['pack', '--pack-destination', out])
    const tgz = readdirSync(out).find((f) => f.endsWith('.tgz'))
    expect(tgz).toBeDefined()
    const files = run(out, 'tar', ['-tzf', join(out, tgz ?? '')])
    expect(files).toContain('package/dist/index.js')
    expect(files).toContain('package/dist/index.d.ts')
    expect(files).toContain('package/dist/aclp.js')
    expect(files).toContain('package/dist/aclp.d.ts')
    expect(files).toContain('package/dist/schemas/index.js')
    expect(files).toContain('package/dist/errors.js')
    expect(files).not.toContain('package/src/')
    expect(files).not.toContain('package/test/')

    const consumer = join(work, 'consumer')
    mkdirSync(consumer)
    writeFileSync(
      join(consumer, 'package.json'),
      JSON.stringify({ name: 'consumer', private: true, type: 'module' }),
    )
    run(consumer, 'pnpm', ['add', '--prefer-offline', '--ignore-scripts', join(out, tgz ?? '')])
    writeFileSync(
      join(consumer, 'check.mjs'),
      `import * as root from '@superaligned/sdk'
import * as aclp from '@superaligned/sdk/aclp'
import * as schemas from '@superaligned/sdk/schemas'
import * as errors from '@superaligned/sdk/errors'
const need = (mod, names) => names.every((n) => n in mod)
const ok =
  need(root, ['createClient', 'makeSuperalignedClient', 'makeBfmClient', 'runPromise', 'RecallRequest', 'RecallResult']) &&
  need(aclp, ['CONTEXT_RESULT_SCHEMA', 'contextResult', 'recallContext', 'recallContextEffect', 'applyFact', 'applyFactEffect', 'createAclpMemoryHandler', 'createMemoryCallbacks']) &&
  need(schemas, ['RecallRequest', 'ApplyBatchRequest', 'Health']) &&
  need(errors, ['NotFound', 'RateLimited', 'TimeoutError', 'ConfigError', 'DecodeError'])
if (!ok) throw new Error('missing export')
const client = root.createClient({ baseUrl: 'http://127.0.0.1:9' })
const eff = await root.runPromise(root.makeSuperalignedClient({ baseUrl: 'http://127.0.0.1:9' }))
const compat = await root.runPromise(root.makeBfmClient({ baseUrl: 'http://127.0.0.1:9' }))
if (typeof client.recall !== 'function' || typeof client.remember !== 'function' || typeof eff.recall !== 'function' || typeof compat.recall !== 'function') throw new Error('missing elemental verbs')
console.log('exports ok')
`,
    )
    expect(run(consumer, 'node', ['check.mjs'])).toContain('exports ok')
  })
})
