import { Effect } from 'effect'
import type { RequestOptions, Settings } from '../config.ts'
import { InvalidRequest, type SuperalignedError } from '../errors.ts'
import { OPERATIONS } from '../operations.ts'
import {
  type ApplyBatchRequest,
  type ApplyBatchResponse,
  type EdgeList,
  type GraphEdgeRecord,
  type GraphNodeRecord,
  type GraphSearchResponse,
  type GraphTraverseRequest,
  type GraphTraverseResponse,
  type LexicalSearchRequest,
  type NodeErased,
  type NodeList,
  type NodeQueryRequest,
  RecallRequest,
  RecallResult,
} from '../schemas/index.ts'
import { call, validated } from '../transport.ts'
import type { GraphEdgeListOptions, GraphViewOptions, graphs } from './graphs.ts'

const DEFAULT_GRAPH = 'default'
const DEFAULT_CORRECTION_REASON = 'corrected by newer memory'

export interface RememberRelation {
  readonly type: string
  readonly target: string
}

export interface RememberInput {
  readonly content: string
  readonly type?: string
  readonly graph?: string
  readonly about?: string
  readonly workspace?: string
  readonly subject?: string
  readonly tags?: readonly string[]
  readonly attrs?: Readonly<Record<string, unknown>>
  readonly confidence?: number
  readonly validAt?: string
  readonly observedAt?: string
  readonly sessionKey?: string
  readonly documentRef?: string
  readonly chunkHash?: string
  readonly origin?: 'explicit' | 'inferred'
  readonly status?: 'active' | 'candidate' | 'dormant'
  readonly scope?: 'user' | 'workspace' | 'org'
  readonly sources?: readonly Readonly<Record<string, unknown>>[]
  readonly links?: readonly Readonly<Record<string, unknown>>[]
  readonly relations?: readonly RememberRelation[]
  readonly derivedFrom?: readonly string[]
  readonly supersedes?: readonly string[]
  readonly ifAbsent?: boolean
  readonly supersedeByKey?: boolean
  readonly idempotencyKey?: string
}

export interface RecallInput extends RecallRequest {
  readonly graph?: string
}

export interface SearchInput extends LexicalSearchRequest {
  readonly graph?: string
}

export interface GetOptions extends GraphViewOptions {
  readonly graph?: string
}

export interface ListInput extends NodeQueryRequest {
  readonly graph?: string
  readonly about?: string
  readonly workspace?: string
}

export interface ListEdgesOptions extends GraphEdgeListOptions {
  readonly graph?: string
}

export interface UpdateInput {
  readonly graph?: string
  readonly attrs?: Readonly<Record<string, unknown>>
  readonly links?: readonly Readonly<Record<string, unknown>>[]
  readonly status?: 'active' | 'candidate' | 'dormant'
  readonly origin?: 'explicit' | 'inferred'
  readonly corroborateSession?: string
  readonly confirm?: boolean
  readonly type?: string
  readonly properties?: Readonly<Record<string, unknown>>
  readonly validAt?: string
  readonly invalidAt?: string
  readonly idempotencyKey?: string
}

export interface CorrectInput {
  readonly content: string
  readonly type?: string
  readonly graph?: string
  readonly about?: string
  readonly workspace?: string
  readonly scope?: 'user' | 'workspace' | 'org'
  readonly tags?: readonly string[]
  readonly attrs?: Readonly<Record<string, unknown>>
  readonly reason?: string
  readonly keepOld?: boolean
  readonly sessionKey?: string
  readonly idempotencyKey?: string
}

export interface RetractInput {
  readonly graph?: string
  readonly cause?: 'direct' | 'correction' | 'dependency'
  readonly reason?: string
  readonly idempotencyKey?: string
}

export interface ForgetOptions extends RequestOptions {
  readonly graph?: string
}

export interface LinkInput {
  readonly from: string
  readonly type: string
  readonly to: string
  readonly graph?: string
  readonly properties?: Readonly<Record<string, unknown>>
  readonly validAt?: string
  readonly invalidAt?: string
  readonly idempotencyKey?: string
}

export interface NeighborsInput extends GraphTraverseRequest {
  readonly graph?: string
}

export interface CreateEntityInput {
  readonly type: string
  readonly name: string
  readonly graph?: string
  readonly attrs?: Readonly<Record<string, unknown>>
  readonly validAt?: string
  readonly invalidAt?: string
  readonly idempotencyKey?: string
}

export interface CloseEntityOptions extends RequestOptions {
  readonly graph?: string
  readonly idempotencyKey?: string
}

export interface BatchInput extends ApplyBatchRequest {
  readonly graph?: string
}

const badInput = (message: string): Effect.Effect<never, SuperalignedError> =>
  Effect.fail(new InvalidRequest({ message, status: 400 }))

const resolveGraph = (settings: Settings, override?: string): string =>
  override ?? settings.graph ?? DEFAULT_GRAPH

export const verbs = (settings: Settings, graphApi: ReturnType<typeof graphs>) => ({
  recall: (
    input: string | RecallInput,
    opts?: RequestOptions,
  ): Effect.Effect<RecallResult, SuperalignedError> => {
    const raw = typeof input === 'string' ? { prompt: input } : input
    const { graph, ...req } = raw
    const targetGraph = graph ?? settings.graph
    if (targetGraph !== undefined) {
      return graphApi.recall(targetGraph, req, opts)
    }
    return validated(RecallRequest, req, 'recall request').pipe(
      Effect.flatMap((body) =>
        call(settings, { op: OPERATIONS.recallsRun, body, response: RecallResult }, opts),
      ),
    )
  },

  remember: (
    input: string | RememberInput,
    opts?: RequestOptions,
  ): Effect.Effect<ApplyBatchResponse, SuperalignedError> => {
    const raw: RememberInput = typeof input === 'string' ? { content: input } : input
    if (raw.ifAbsent && raw.supersedeByKey) {
      return badInput('supersedeByKey cannot be combined with ifAbsent')
    }
    const relations = raw.relations ?? []
    const procedure = raw.type?.trim().toLowerCase() === 'procedure'
    const origin = raw.origin ?? (procedure && raw.status === undefined ? 'explicit' : undefined)
    const writeOp: Record<string, unknown> = {
      op: 'write',
      content: raw.content,
      category: raw.type ?? 'fact',
      ...(relations.length > 0 ? { ref_id: 'm1' } : {}),
      ...(raw.about !== undefined ? { entity_ref: raw.about } : {}),
      ...(raw.workspace !== undefined ? { workspace: raw.workspace } : {}),
      ...(raw.subject !== undefined ? { subject: raw.subject } : {}),
      ...(raw.tags !== undefined ? { tags: [...raw.tags] } : {}),
      ...(raw.attrs !== undefined ? { structured_attributes: { ...raw.attrs } } : {}),
      ...(raw.confidence !== undefined ? { confidence: raw.confidence } : {}),
      ...(raw.validAt !== undefined ? { valid_at: raw.validAt } : {}),
      ...(raw.observedAt !== undefined ? { observed_at: raw.observedAt } : {}),
      ...(raw.sessionKey !== undefined ? { session_key: raw.sessionKey } : {}),
      ...(raw.documentRef !== undefined ? { document_ref: raw.documentRef } : {}),
      ...(raw.chunkHash !== undefined ? { chunk_hash: raw.chunkHash } : {}),
      ...(origin !== undefined ? { origin } : {}),
      ...(raw.status !== undefined ? { status: raw.status } : {}),
      ...(raw.scope !== undefined ? { scope: raw.scope } : {}),
      ...(raw.sources !== undefined ? { sources: raw.sources.map((s) => ({ ...s })) } : {}),
      ...(raw.links !== undefined ? { links: raw.links.map((l) => ({ ...l })) } : {}),
      ...(raw.derivedFrom !== undefined ? { derived_from: [...raw.derivedFrom] } : {}),
      ...(raw.supersedes !== undefined ? { supersedes: [...raw.supersedes] } : {}),
      ...(raw.supersedeByKey
        ? { condition: 'supersede_by_key' }
        : raw.ifAbsent
          ? { condition: 'if_absent_by_hash' }
          : {}),
    }
    const operations: Record<string, unknown>[] = [writeOp]
    for (const rel of relations) {
      operations.push({ op: 'add_edge', type: rel.type, from: 'm1', to: rel.target })
    }
    const batch: ApplyBatchRequest = {
      operations,
      ...(raw.idempotencyKey !== undefined ? { idempotency_key: raw.idempotencyKey } : {}),
      ...(raw.sessionKey !== undefined ? { session_key: raw.sessionKey } : {}),
    }
    return graphApi.apply(resolveGraph(settings, raw.graph), batch, opts)
  },

  search: (
    input: string | SearchInput,
    opts?: RequestOptions,
  ): Effect.Effect<GraphSearchResponse, SuperalignedError> => {
    const raw = typeof input === 'string' ? { text: input } : input
    const { graph, ...req } = raw
    return graphApi.search.lexical(resolveGraph(settings, graph), req, opts)
  },

  get: (id: string, opts?: GetOptions): Effect.Effect<GraphNodeRecord, SuperalignedError> => {
    const { graph, ...view } = opts ?? {}
    return graphApi.nodes.get(resolveGraph(settings, graph), id, view)
  },

  getEdge: (id: string, opts?: GetOptions): Effect.Effect<GraphEdgeRecord, SuperalignedError> => {
    const { graph, ...view } = opts ?? {}
    return graphApi.edges.get(resolveGraph(settings, graph), id, view)
  },

  list: (input?: ListInput, opts?: RequestOptions): Effect.Effect<NodeList, SuperalignedError> => {
    const { graph, about, workspace, where, ...rest } = input ?? {}
    const mergedWhere: Record<string, unknown> = { ...(where ?? {}) }
    if (about !== undefined) {
      mergedWhere.entityRef = about
    }
    if (workspace !== undefined) {
      mergedWhere.workspace = workspace
    }
    const req: NodeQueryRequest = {
      ...rest,
      ...(Object.keys(mergedWhere).length > 0 ? { where: mergedWhere } : {}),
    }
    return graphApi.query(resolveGraph(settings, graph), req, opts)
  },

  listEdges: (opts?: ListEdgesOptions): Effect.Effect<EdgeList, SuperalignedError> => {
    const { graph, ...rest } = opts ?? {}
    return graphApi.edges.list(resolveGraph(settings, graph), rest)
  },

  update: (
    id: string,
    input: UpdateInput,
    opts?: RequestOptions,
  ): Effect.Effect<ApplyBatchResponse, SuperalignedError> => {
    const hasEntity =
      input.type !== undefined ||
      input.properties !== undefined ||
      input.validAt !== undefined ||
      input.invalidAt !== undefined
    const hasLifecycle =
      input.status !== undefined ||
      input.origin !== undefined ||
      input.corroborateSession !== undefined ||
      input.confirm === true
    const hasMemory = input.attrs !== undefined || input.links !== undefined || hasLifecycle
    if (hasEntity && hasMemory) {
      return badInput(
        'cannot combine entity replacement (type/properties) with memory updates (attrs/links/lifecycle)',
      )
    }
    const operations: Record<string, unknown>[] = []
    if (hasEntity) {
      if (input.type === undefined) {
        return badInput('type is required when replacing entity properties')
      }
      operations.push({
        op: 'set_node',
        id,
        type: input.type,
        ...(input.properties !== undefined ? { properties: { ...input.properties } } : {}),
        ...(input.validAt !== undefined ? { valid_at: input.validAt } : {}),
        ...(input.invalidAt !== undefined ? { invalid_at: input.invalidAt } : {}),
      })
    } else {
      if (input.attrs !== undefined) {
        operations.push({ op: 'update_attributes', target_id: id, patch: { ...input.attrs } })
      }
      if (input.links !== undefined) {
        operations.push({
          op: 'add_links',
          target_id: id,
          links: input.links.map((l) => ({ ...l })),
        })
      }
      if (hasLifecycle) {
        operations.push({
          op: 'update_lifecycle',
          target_id: id,
          ...(input.status !== undefined ? { status: input.status } : {}),
          ...(input.origin !== undefined ? { origin: input.origin } : {}),
          ...(input.corroborateSession !== undefined
            ? { corroborate_session: input.corroborateSession }
            : {}),
          ...(input.confirm === true ? { confirm: true } : {}),
        })
      }
    }
    if (operations.length === 0) {
      return badInput(
        'update requires at least one of attrs, links, status, origin, confirm, corroborateSession, or properties',
      )
    }
    const batch: ApplyBatchRequest = {
      operations,
      ...(input.idempotencyKey !== undefined ? { idempotency_key: input.idempotencyKey } : {}),
    }
    return graphApi.apply(resolveGraph(settings, input.graph), batch, opts)
  },

  correct: (
    id: string,
    input: string | CorrectInput,
    opts?: RequestOptions,
  ): Effect.Effect<ApplyBatchResponse, SuperalignedError> => {
    const raw: CorrectInput = typeof input === 'string' ? { content: input } : input
    const writeOp: Record<string, unknown> = {
      op: 'write',
      ref_id: 'c1',
      content: raw.content,
      category: raw.type ?? 'correction',
      origin: 'explicit',
      status: 'active',
      ...(raw.about !== undefined ? { entity_ref: raw.about } : {}),
      ...(raw.workspace !== undefined ? { workspace: raw.workspace } : {}),
      ...(raw.scope !== undefined ? { scope: raw.scope } : {}),
      ...(raw.sessionKey !== undefined ? { session_key: raw.sessionKey } : {}),
      ...(raw.attrs !== undefined ? { structured_attributes: { ...raw.attrs } } : {}),
      ...(raw.tags !== undefined ? { tags: [...raw.tags] } : {}),
      ...(raw.keepOld === true
        ? {}
        : {
            supersedes: [id],
            supersession_cause: 'correction',
            retraction_reason: raw.reason ?? DEFAULT_CORRECTION_REASON,
          }),
    }
    const batch: ApplyBatchRequest = {
      operations: [writeOp, { op: 'add_edge', type: 'corrects', from: 'c1', to: id }],
      ...(raw.idempotencyKey !== undefined ? { idempotency_key: raw.idempotencyKey } : {}),
      ...(raw.sessionKey !== undefined ? { session_key: raw.sessionKey } : {}),
    }
    return graphApi.apply(resolveGraph(settings, raw.graph), batch, opts)
  },

  retract: (
    id: string,
    input?: RetractInput,
    opts?: RequestOptions,
  ): Effect.Effect<ApplyBatchResponse, SuperalignedError> => {
    const op: Record<string, unknown> = {
      op: 'retract',
      target_id: id,
      ...(input?.cause !== undefined ? { cause: input.cause } : {}),
      ...(input?.reason !== undefined ? { reason: input.reason } : {}),
    }
    const batch: ApplyBatchRequest = {
      operations: [op],
      ...(input?.idempotencyKey !== undefined ? { idempotency_key: input.idempotencyKey } : {}),
    }
    return graphApi.apply(resolveGraph(settings, input?.graph), batch, opts)
  },

  forget: (id: string, opts?: ForgetOptions): Effect.Effect<NodeErased, SuperalignedError> => {
    const { graph, ...reqOpts } = opts ?? {}
    return graphApi.nodes.erase(resolveGraph(settings, graph), id, reqOpts)
  },

  link: (
    input: LinkInput,
    opts?: RequestOptions,
  ): Effect.Effect<ApplyBatchResponse, SuperalignedError> => {
    const op: Record<string, unknown> = {
      op: 'add_edge',
      type: input.type,
      from: input.from,
      to: input.to,
      ...(input.properties !== undefined ? { properties: { ...input.properties } } : {}),
      ...(input.validAt !== undefined ? { valid_at: input.validAt } : {}),
      ...(input.invalidAt !== undefined ? { invalid_at: input.invalidAt } : {}),
    }
    const batch: ApplyBatchRequest = {
      operations: [op],
      ...(input.idempotencyKey !== undefined ? { idempotency_key: input.idempotencyKey } : {}),
    }
    return graphApi.apply(resolveGraph(settings, input.graph), batch, opts)
  },

  neighbors: (
    input: string | NeighborsInput,
    opts?: RequestOptions,
  ): Effect.Effect<GraphTraverseResponse, SuperalignedError> => {
    const raw: NeighborsInput = typeof input === 'string' ? { seeds: [input] } : input
    const { graph, ...req } = raw
    return graphApi.traverse(resolveGraph(settings, graph), req, opts)
  },

  createEntity: (
    input: CreateEntityInput,
    opts?: RequestOptions,
  ): Effect.Effect<ApplyBatchResponse, SuperalignedError> => {
    const op: Record<string, unknown> = {
      op: 'add_node',
      ref_id: 'e1',
      type: input.type,
      properties: { ...(input.attrs ?? {}), name: input.name },
      ...(input.validAt !== undefined ? { valid_at: input.validAt } : {}),
      ...(input.invalidAt !== undefined ? { invalid_at: input.invalidAt } : {}),
    }
    const batch: ApplyBatchRequest = {
      operations: [op],
      ...(input.idempotencyKey !== undefined ? { idempotency_key: input.idempotencyKey } : {}),
    }
    return graphApi.apply(resolveGraph(settings, input.graph), batch, opts)
  },

  closeEntity: (
    id: string,
    opts?: CloseEntityOptions,
  ): Effect.Effect<ApplyBatchResponse, SuperalignedError> => {
    const { graph, idempotencyKey, ...reqOpts } = opts ?? {}
    const batch: ApplyBatchRequest = {
      operations: [{ op: 'close_node', id }],
      ...(idempotencyKey !== undefined ? { idempotency_key: idempotencyKey } : {}),
    }
    return graphApi.apply(resolveGraph(settings, graph), batch, reqOpts)
  },

  batch: (
    input: BatchInput,
    opts?: RequestOptions,
  ): Effect.Effect<ApplyBatchResponse, SuperalignedError> => {
    const { graph, ...req } = input
    return graphApi.apply(resolveGraph(settings, graph), req, opts)
  },
})
