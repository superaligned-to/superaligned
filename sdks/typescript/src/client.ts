import { Effect } from 'effect'
import {
  parseSettings,
  type RequestOptions,
  type Settings,
  type SuperalignedOptions,
  settingsOf,
} from './config.ts'
import { ConfigError } from './errors.ts'
import {
  type GraphEdgeListOptions,
  type GraphEventListOptions,
  type GraphNodeListOptions,
  type GraphViewOptions,
  graphs,
  type SchemaExportOptions,
} from './groups/graphs.ts'
import { health } from './groups/health.ts'
import {
  type BatchInput,
  type CloseEntityOptions,
  type CorrectInput,
  type CreateEntityInput,
  type ForgetOptions,
  type GetOptions,
  type LinkInput,
  type ListEdgesOptions,
  type ListInput,
  type NeighborsInput,
  type RecallInput,
  type RememberInput,
  type RetractInput,
  type SearchInput,
  type UpdateInput,
  verbs,
} from './groups/verbs.ts'
import { runPromise } from './promise.ts'
import type {
  ApplyBatchRequest,
  ApplyBatchResponse,
  BindGraphOntologyRequest,
  BindGraphSchemaRequest,
  CreateGraphRequest,
  EdgeList,
  EmitEventRequest,
  EmitEventResponse,
  GraphDeleted,
  GraphEdgeRecord,
  GraphGcRequest,
  GraphGcResponse,
  GraphInfo,
  GraphList,
  GraphNodeRecord,
  GraphSearchResponse,
  GraphStats,
  GraphTraverseRequest,
  GraphTraverseResponse,
  Health,
  LexicalSearchRequest,
  ListEventsResponse,
  NodeErased,
  NodeList,
  NodeQueryRequest,
  RecallRequest,
  RecallResult,
  SchemaDocument,
  SchemaImportOutcome,
  UpdateGraphRequest,
} from './schemas/index.ts'

type VerbsApi = ReturnType<typeof verbs>
type GraphsApi = ReturnType<typeof graphs>

export interface SuperalignedClient extends VerbsApi {
  readonly health: ReturnType<typeof health>
  readonly graphs: GraphsApi
  readonly graph: (name: string) => SuperalignedClient
}

const buildEffectClient = (settings: Settings): SuperalignedClient => {
  const graphApi = graphs(settings)
  return {
    health: health(settings),
    ...verbs(settings, graphApi),
    graphs: graphApi,
    graph: (name: string) => buildEffectClient({ ...settings, graph: name }),
  }
}

export const makeSuperalignedClient = (
  opts: SuperalignedOptions,
): Effect.Effect<SuperalignedClient, ConfigError> =>
  settingsOf(opts).pipe(Effect.map(buildEffectClient))

export interface SuperalignedPromiseGraphs {
  list(opts?: RequestOptions): Promise<GraphList>
  create(input: CreateGraphRequest, opts?: RequestOptions): Promise<GraphInfo>
  get(graph: string, opts?: RequestOptions): Promise<GraphInfo>
  update(graph: string, input: UpdateGraphRequest, opts?: RequestOptions): Promise<GraphInfo>
  delete(graph: string, opts?: RequestOptions): Promise<GraphDeleted>
  stats(graph: string, opts?: RequestOptions): Promise<GraphStats>
  gc(graph: string, input?: GraphGcRequest, opts?: RequestOptions): Promise<GraphGcResponse>
  apply(graph: string, input: ApplyBatchRequest, opts?: RequestOptions): Promise<ApplyBatchResponse>
  query(graph: string, input: NodeQueryRequest, opts?: RequestOptions): Promise<NodeList>
  traverse(
    graph: string,
    input: GraphTraverseRequest,
    opts?: RequestOptions,
  ): Promise<GraphTraverseResponse>
  recall(graph: string, input: RecallRequest, opts?: RequestOptions): Promise<RecallResult>
  readonly nodes: {
    list(graph: string, opts?: GraphNodeListOptions): Promise<NodeList>
    get(graph: string, id: string, opts?: GraphViewOptions): Promise<GraphNodeRecord>
    erase(graph: string, id: string, opts?: RequestOptions): Promise<NodeErased>
  }
  readonly edges: {
    list(graph: string, opts?: GraphEdgeListOptions): Promise<EdgeList>
    get(graph: string, id: string, opts?: GraphViewOptions): Promise<GraphEdgeRecord>
  }
  readonly search: {
    lexical(
      graph: string,
      input: LexicalSearchRequest,
      opts?: RequestOptions,
    ): Promise<GraphSearchResponse>
  }
  readonly schema: {
    export(graph: string, opts?: SchemaExportOptions): Promise<SchemaDocument>
    bind(graph: string, input: BindGraphSchemaRequest, opts?: RequestOptions): Promise<GraphInfo>
    import(
      graph: string,
      input: SchemaDocument,
      opts?: RequestOptions,
    ): Promise<SchemaImportOutcome>
  }
  readonly ontology: {
    export(graph: string, opts?: SchemaExportOptions): Promise<SchemaDocument>
    bind(graph: string, input: BindGraphOntologyRequest, opts?: RequestOptions): Promise<GraphInfo>
    import(
      graph: string,
      input: SchemaDocument,
      opts?: RequestOptions,
    ): Promise<SchemaImportOutcome>
  }
  readonly events: {
    emit(graph: string, input: EmitEventRequest, opts?: RequestOptions): Promise<EmitEventResponse>
    list(graph: string, opts?: GraphEventListOptions): Promise<ListEventsResponse>
  }
}

export interface SuperalignedPromiseClient {
  readonly effect: SuperalignedClient
  readonly graphs: SuperalignedPromiseGraphs
  graph(name: string): SuperalignedPromiseClient
  health(opts?: RequestOptions): Promise<Health>
  recall(input: string | RecallInput, opts?: RequestOptions): Promise<RecallResult>
  remember(input: string | RememberInput, opts?: RequestOptions): Promise<ApplyBatchResponse>
  search(input: string | SearchInput, opts?: RequestOptions): Promise<GraphSearchResponse>
  get(id: string, opts?: GetOptions): Promise<GraphNodeRecord>
  getEdge(id: string, opts?: GetOptions): Promise<GraphEdgeRecord>
  list(input?: ListInput, opts?: RequestOptions): Promise<NodeList>
  listEdges(opts?: ListEdgesOptions): Promise<EdgeList>
  update(id: string, input: UpdateInput, opts?: RequestOptions): Promise<ApplyBatchResponse>
  correct(
    id: string,
    input: string | CorrectInput,
    opts?: RequestOptions,
  ): Promise<ApplyBatchResponse>
  retract(id: string, input?: RetractInput, opts?: RequestOptions): Promise<ApplyBatchResponse>
  forget(id: string, opts?: ForgetOptions): Promise<NodeErased>
  link(input: LinkInput, opts?: RequestOptions): Promise<ApplyBatchResponse>
  neighbors(input: string | NeighborsInput, opts?: RequestOptions): Promise<GraphTraverseResponse>
  createEntity(input: CreateEntityInput, opts?: RequestOptions): Promise<ApplyBatchResponse>
  closeEntity(id: string, opts?: CloseEntityOptions): Promise<ApplyBatchResponse>
  batch(input: BatchInput, opts?: RequestOptions): Promise<ApplyBatchResponse>
}

const run = <A, E>(effect: Effect.Effect<A, E>, opts?: RequestOptions): Promise<A> =>
  runPromise(effect, opts?.signal === undefined ? undefined : { signal: opts.signal })

const wrapPromiseClient = (client: SuperalignedClient): SuperalignedPromiseClient => ({
  effect: client,
  graph: (name) => wrapPromiseClient(client.graph(name)),
  health: (opts) => run(client.health(opts), opts),
  recall: (input, opts) => run(client.recall(input, opts), opts),
  remember: (input, opts) => run(client.remember(input, opts), opts),
  search: (input, opts) => run(client.search(input, opts), opts),
  get: (id, opts) => run(client.get(id, opts), opts),
  getEdge: (id, opts) => run(client.getEdge(id, opts), opts),
  list: (input, opts) => run(client.list(input, opts), opts),
  listEdges: (opts) => run(client.listEdges(opts), opts),
  update: (id, input, opts) => run(client.update(id, input, opts), opts),
  correct: (id, input, opts) => run(client.correct(id, input, opts), opts),
  retract: (id, input, opts) => run(client.retract(id, input, opts), opts),
  forget: (id, opts) => run(client.forget(id, opts), opts),
  link: (input, opts) => run(client.link(input, opts), opts),
  neighbors: (input, opts) => run(client.neighbors(input, opts), opts),
  createEntity: (input, opts) => run(client.createEntity(input, opts), opts),
  closeEntity: (id, opts) => run(client.closeEntity(id, opts), opts),
  batch: (input, opts) => run(client.batch(input, opts), opts),
  graphs: {
    list: (opts) => run(client.graphs.list(opts), opts),
    create: (input, opts) => run(client.graphs.create(input, opts), opts),
    get: (graph, opts) => run(client.graphs.get(graph, opts), opts),
    update: (graph, input, opts) => run(client.graphs.update(graph, input, opts), opts),
    delete: (graph, opts) => run(client.graphs.delete(graph, opts), opts),
    stats: (graph, opts) => run(client.graphs.stats(graph, opts), opts),
    gc: (graph, input, opts) => run(client.graphs.gc(graph, input, opts), opts),
    apply: (graph, input, opts) => run(client.graphs.apply(graph, input, opts), opts),
    query: (graph, input, opts) => run(client.graphs.query(graph, input, opts), opts),
    traverse: (graph, input, opts) => run(client.graphs.traverse(graph, input, opts), opts),
    recall: (graph, input, opts) => run(client.graphs.recall(graph, input, opts), opts),
    nodes: {
      list: (graph, opts) => run(client.graphs.nodes.list(graph, opts), opts),
      get: (graph, id, opts) => run(client.graphs.nodes.get(graph, id, opts), opts),
      erase: (graph, id, opts) => run(client.graphs.nodes.erase(graph, id, opts), opts),
    },
    edges: {
      list: (graph, opts) => run(client.graphs.edges.list(graph, opts), opts),
      get: (graph, id, opts) => run(client.graphs.edges.get(graph, id, opts), opts),
    },
    search: {
      lexical: (graph, input, opts) => run(client.graphs.search.lexical(graph, input, opts), opts),
    },
    schema: {
      export: (graph, opts) => run(client.graphs.schema.export(graph, opts), opts),
      bind: (graph, input, opts) => run(client.graphs.schema.bind(graph, input, opts), opts),
      import: (graph, input, opts) => run(client.graphs.schema.import(graph, input, opts), opts),
    },
    ontology: {
      export: (graph, opts) => run(client.graphs.ontology.export(graph, opts), opts),
      bind: (graph, input, opts) => run(client.graphs.ontology.bind(graph, input, opts), opts),
      import: (graph, input, opts) => run(client.graphs.ontology.import(graph, input, opts), opts),
    },
    events: {
      emit: (graph, input, opts) => run(client.graphs.events.emit(graph, input, opts), opts),
      list: (graph, opts) => run(client.graphs.events.list(graph, opts), opts),
    },
  },
})

export const createClient = (opts: SuperalignedOptions): SuperalignedPromiseClient => {
  const parsed = parseSettings(opts)
  if (parsed instanceof ConfigError) {
    throw parsed
  }
  return wrapPromiseClient(buildEffectClient(parsed))
}
