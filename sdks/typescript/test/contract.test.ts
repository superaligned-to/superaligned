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
  readonly components?: {
    readonly schemas?: Record<string, { readonly properties?: Record<string, unknown> }>
  }
}
interface Body {
  readonly content?: Record<string, { example?: unknown }>
}

const read = (path: string): string => readFileSync(new URL(path, import.meta.url), 'utf8')
const spec: Spec = JSON.parse(read('../contracts/openapi.json'))

const operations = Object.entries(spec.paths).flatMap(([path, methods]) =>
  Object.entries(methods).map(([method, op]) => ({
    path,
    method: method.toUpperCase(),
    id: op.operationId ?? '',
  })),
)

describe('vendored contract', () => {
  it('has a method for every implemented operation, at the same method and path', () => {
    for (const op of Object.values(OPERATIONS)) {
      expect(operations, op.id).toContainEqual({ path: op.path, method: op.method, id: op.id })
    }
  })

  it('has an operation for every method', () => {
    const implemented = new Set(Object.values(OPERATIONS).map((op) => op.id))
    for (const op of operations) {
      expect(implemented.has(op.id), `${op.id} (${op.path})`).toBe(true)
    }
  })
})

const bodies: ReadonlyArray<readonly [string, Schema.Decoder<unknown>, Schema.Decoder<unknown>]> = [
  ['recalls.run', S.RecallRequest, S.RecallResult],
  ['graphs.recall', S.RecallRequest, S.RecallResult],
  ['graphs.stats', S.GraphStats, S.GraphStats],
  ['graphs.update', S.UpdateGraphRequest, S.GraphInfo],
  ['graphs.gc', S.GraphGcRequest, S.GraphGcResponse],
  ['graphs.schema.bind', S.BindGraphSchemaRequest, S.GraphInfo],
  ['graphs.traverse', S.GraphTraverseRequest, S.GraphTraverseResponse],
  ['graphs.events.emit', S.EmitEventRequest, S.EmitEventResponse],
  ['graphs.events.list', S.ListEventsResponse, S.ListEventsResponse],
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
      expect(ex.request !== undefined || ex.responses.length > 0).toBe(true)
      if (ex.request !== undefined) {
        expect(() => Schema.decodeUnknownSync(request)(ex.request)).not.toThrow()
      }
      for (const body of ex.responses) {
        expect(() => Schema.decodeUnknownSync(response)(body)).not.toThrow()
      }
    })
  }

  it('RecalledMemory decodes minimal and enriched payloads', () => {
    const decode = Schema.decodeUnknownSync(S.RecalledMemory)
    expect(decode({ id: 'm1', content: 'hi' })).toEqual({ id: 'm1', content: 'hi' })
    expect(
      decode({
        id: 'm2',
        content: 'uses postgres',
        category: 'decision',
        entityRef: 'repository:backend',
        workspace: 'chat:ops',
        scope: 'task',
        threadId: 'sess-1',
        sourceSessions: ['sess-1'],
        relations: [{ edge: 'depends_on', target: 'm1', targetLabel: 'storage layer' }],
        codePaths: ['src/db.ts'],
        codeSymbols: ['openPool'],
        pinned: true,
      }),
    ).toEqual({
      id: 'm2',
      content: 'uses postgres',
      category: 'decision',
      entityRef: 'repository:backend',
      workspace: 'chat:ops',
      scope: 'task',
      threadId: 'sess-1',
      sourceSessions: ['sess-1'],
      relations: [{ edge: 'depends_on', target: 'm1', targetLabel: 'storage layer' }],
      codePaths: ['src/db.ts'],
      codeSymbols: ['openPool'],
      pinned: true,
    })
  })

  it('RecalledPlaybook decodes active and stale payloads', () => {
    const decode = Schema.decodeUnknownSync(S.RecalledPlaybook)
    expect(
      decode({
        id: 'pb-1',
        nodeType: 'playbook',
        name: 'Deploy Prod',
        lifecycle: 'active',
        context: '[PLAYBOOK: Deploy Prod | ACTIVE]',
      }),
    ).toEqual({
      id: 'pb-1',
      nodeType: 'playbook',
      name: 'Deploy Prod',
      lifecycle: 'active',
      context: '[PLAYBOOK: Deploy Prod | ACTIVE]',
    })
    expect(
      decode({
        id: 'pb-2',
        nodeType: 'runbook',
        name: 'Failover',
        lifecycle: 'stale',
        staleReason: 'Dependency changed',
        context: '[RUNBOOK: Failover | STALE]',
      }),
    ).toEqual({
      id: 'pb-2',
      nodeType: 'runbook',
      name: 'Failover',
      lifecycle: 'stale',
      staleReason: 'Dependency changed',
      context: '[RUNBOOK: Failover | STALE]',
    })
  })

  it('RecallRequest matches OpenAPI properties and preserves principal and includeCandidates', () => {
    const openapiProps = Object.keys(
      spec.components?.schemas?.RecallRequest?.properties ?? {},
    ).sort()
    expect(openapiProps.length).toBeGreaterThan(0)
    expect(Object.keys(S.RecallRequest.fields).sort()).toEqual(openapiProps)

    const payload = {
      prompt: 'who am I?',
      principal: 'person:alice',
      includeCandidates: true,
      minRelevance: 0.3,
      strictWorkspace: false,
    }
    expect(Schema.decodeUnknownSync(S.RecallRequest)(payload)).toEqual(payload)
  })

  it('CreateGraphRequest accepts <profile> and <profile>@<rev> strings under schema and the old name', () => {
    const decode = Schema.decodeUnknownSync(S.CreateGraphRequest)
    for (const req of [
      { name: 'team', schema: 'founder' },
      { name: 'team-rev', schema: 'onto_team@2' },
      { name: 'team', ontology: 'founder' },
      { name: 'team-rev', ontology: 'onto_team@2' },
    ]) {
      expect(decode(req)).toEqual(req)
    }
  })
})
