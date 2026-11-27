import { createHash } from 'node:crypto'
import { readFileSync } from 'node:fs'
import { Schema } from 'effect'
import { describe, expect, it } from 'vitest'
import { OPERATIONS } from '../src/operations.ts'
import * as S from '../src/schemas/index.ts'

interface Spec {
  readonly paths: Record<
    string,
    Record<string, { operationId?: string; requestBody?: Body; responses: Record<string, Body> }>
  >
}
interface Body {
  readonly content?: Record<string, { example?: unknown }>
}

const read = (path: string): string => readFileSync(new URL(path, import.meta.url), 'utf8')
const spec: Spec = JSON.parse(read('../contracts/openapi.json'))
const pin: { sha256: string } = JSON.parse(read('../contracts/bfm.json'))

const operations = Object.entries(spec.paths).flatMap(([path, methods]) =>
  Object.entries(methods).map(([method, op]) => ({
    path,
    method: method.toUpperCase(),
    id: op.operationId ?? '',
  })),
)

const notImplemented = [
  'me',
  'diagnostics',
  'settings.get',
  'memories.confirm',
  'graph',
  'recalls.diagnose',
  'ingest.stream',
  'ingestLog.list',
  'ingestLog.health',
  'ingestQueue.list',
  'ingestQueue.stats',
  'ingestQueue.retry',
  'activity',
  'imports.start',
  'imports.get',
  'documents.list',
  'corrections.undo',
  'purges.run',
]

describe('vendored contract', () => {
  it('is the pinned file', () => {
    expect(createHash('sha256').update(read('../contracts/openapi.json')).digest('hex')).toBe(
      pin.sha256,
    )
  })

  it('has a method for every implemented operation, at the same method and path', () => {
    for (const op of Object.values(OPERATIONS)) {
      expect(operations, op.id).toContainEqual({ path: op.path, method: op.method, id: op.id })
    }
  })

  it('has an operation for every method', () => {
    const implemented = new Set(Object.values(OPERATIONS).map((op) => op.id))
    for (const op of operations) {
      expect(implemented.has(op.id) || notImplemented.includes(op.id), op.id).toBe(true)
      if (op.path.startsWith('/v1/graphs')) {
        expect(implemented.has(op.id), `${op.id} (${op.path})`).toBe(true)
      }
    }
    for (const id of notImplemented) {
      expect(implemented.has(id), id).toBe(false)
      expect(
        operations.some((op) => op.id === id),
        id,
      ).toBe(true)
    }
  })
})

const bodies: ReadonlyArray<readonly [string, Schema.Decoder<unknown>, Schema.Decoder<unknown>]> = [
  ['health', S.Health, S.Health],
  ['memories.write', S.MemoryWrite, S.MemoryWritten],
  ['memories.get', S.MemoryFile, S.MemoryFile],
  ['memories.update', S.MemoryAttributesPatch, S.MemoryFile],
  ['memories.link', S.MemoryLinksAdd, S.MemoryFile],
  ['memories.forget', S.MemoryForgotten, S.MemoryForgotten],
  ['recalls.run', S.RecallRequest, S.RecallResult],
  ['recalls.list', S.RecallLog, S.RecallLog],
  ['recalls.feedback', S.RecallFeedback, S.RecallFeedbackResult],
  ['turns.send', S.TurnRequest, S.TurnResult],
  ['graphs.projections.put', S.PutProjectionRequest, S.ProjectionRecord],
  ['graphs.traverse', S.GraphTraverseRequest, S.GraphTraverseResponse],
  ['graphs.paths', S.GraphPathRequest, S.GraphPathResponse],
  ['graphs.pagerank', S.GraphPageRankRequest, S.GraphPageRankResponse],
]

const examples = (id: string) => {
  const found = Object.values(spec.paths)
    .flatMap((methods) => Object.values(methods))
    .find((op) => op.operationId === id)
  const pick = (b: Body | undefined) => b?.content?.['application/json']?.example
  return {
    request: pick(found?.requestBody),
    responses: Object.values(found?.responses ?? {})
      .map(pick)
      .filter((e) => e !== undefined),
  }
}

describe('documented examples', () => {
  for (const [id, request, response] of bodies) {
    it(`${id} examples decode`, () => {
      const ex = examples(id)
      if (ex.request !== undefined) {
        expect(() => Schema.decodeUnknownSync(request)(ex.request)).not.toThrow()
      }
      for (const body of ex.responses) {
        expect(() => Schema.decodeUnknownSync(response)(body)).not.toThrow()
      }
    })
  }

  it('ingest.send examples decode', () => {
    const ex = examples('ingest.send')
    expect(() => Schema.decodeUnknownSync(S.IngestBatch)(ex.request)).not.toThrow()
    expect(ex.responses.length).toBeGreaterThan(0)
    for (const body of ex.responses) {
      expect(() => Schema.decodeUnknownSync(S.IngestResult)(body)).not.toThrow()
    }
  })

  it('the recall example is documented with a response', () => {
    expect(examples('recalls.run').responses.length).toBeGreaterThan(0)
  })
})
