import { Effect } from 'effect'
import type { RequestOptions, Settings } from '../config.ts'
import type { SuperalignedError } from '../errors.ts'
import { OPERATIONS } from '../operations.ts'
import {
  ApplyBatchRequest,
  ApplyBatchResponse,
  BindGraphOntologyRequest,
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
  LexicalSearchRequest,
  ListEventsResponse,
  NodeErased,
  NodeList,
  NodeQueryRequest,
  OntologyDocument,
  OntologyImportOutcome,
  RecallRequest,
  RecallResult,
  UpdateGraphRequest,
} from '../schemas/index.ts'
import { call, graphPathOf, validated } from '../transport.ts'

export interface GraphViewOptions extends RequestOptions {
  readonly revision?: number
  readonly as_of?: string
}

export interface GraphNodeListOptions extends GraphViewOptions {
  readonly type?: string
  readonly limit?: number
  readonly offset?: number
}

export interface GraphEdgeListOptions extends GraphViewOptions {
  readonly type?: string
  readonly from?: string
  readonly to?: string
  readonly limit?: number
  readonly offset?: number
}

export interface OntologyExportOptions extends RequestOptions {
  readonly revision?: number
}

export interface GraphEventListOptions extends RequestOptions {
  readonly after?: number
  readonly kind?: string | readonly string[]
  readonly workspace?: string
  readonly target?: string
  readonly limit?: number
}

export interface OntologyGroup {
  export(
    graph: string,
    opts?: OntologyExportOptions,
  ): Effect.Effect<OntologyDocument, SuperalignedError>
  bind(
    graph: string,
    input: BindGraphOntologyRequest,
    opts?: RequestOptions,
  ): Effect.Effect<GraphInfo, SuperalignedError>
  import(
    graph: string,
    input: OntologyDocument,
    opts?: RequestOptions,
  ): Effect.Effect<OntologyImportOutcome, SuperalignedError>
}

export const graphs = (settings: Settings) => {
  const ontology: OntologyGroup = {
    export: (graph, opts) =>
      call(
        settings,
        {
          op: OPERATIONS.graphsOntologyExport,
          path: graphPathOf(OPERATIONS.graphsOntologyExport, graph),
          query: { revision: opts?.revision },
          response: OntologyDocument,
        },
        opts,
      ),
    bind: (graph, input, opts) =>
      validated(BindGraphOntologyRequest, input, 'ontology bind').pipe(
        Effect.flatMap((body) =>
          call(
            settings,
            {
              op: OPERATIONS.graphsOntologyBind,
              path: graphPathOf(OPERATIONS.graphsOntologyBind, graph),
              body,
              response: GraphInfo,
            },
            opts,
          ),
        ),
      ),
    import: (graph, input, opts) =>
      validated(OntologyDocument, input, 'ontology import').pipe(
        Effect.flatMap((body) =>
          call(
            settings,
            {
              op: OPERATIONS.graphsOntologyImport,
              path: graphPathOf(OPERATIONS.graphsOntologyImport, graph),
              body,
              response: OntologyImportOutcome,
            },
            opts,
          ),
        ),
      ),
  }

  return {
    list: (opts?: RequestOptions): Effect.Effect<GraphList, SuperalignedError> =>
      call(settings, { op: OPERATIONS.graphsList, response: GraphList }, opts),

    create: (
      input: CreateGraphRequest,
      opts?: RequestOptions,
    ): Effect.Effect<GraphInfo, SuperalignedError> =>
      validated(CreateGraphRequest, input, 'create graph request').pipe(
        Effect.flatMap((body) =>
          call(
            settings,
            {
              op: OPERATIONS.graphsCreate,
              body,
              response: GraphInfo,
              accept: [201],
            },
            opts,
          ),
        ),
      ),

    get: (graph: string, opts?: RequestOptions): Effect.Effect<GraphInfo, SuperalignedError> =>
      call(
        settings,
        {
          op: OPERATIONS.graphsGet,
          path: graphPathOf(OPERATIONS.graphsGet, graph),
          response: GraphInfo,
        },
        opts,
      ),

    update: (
      graph: string,
      input: UpdateGraphRequest,
      opts?: RequestOptions,
    ): Effect.Effect<GraphInfo, SuperalignedError> =>
      validated(UpdateGraphRequest, input, 'update graph request').pipe(
        Effect.flatMap((body) =>
          call(
            settings,
            {
              op: OPERATIONS.graphsUpdate,
              path: graphPathOf(OPERATIONS.graphsUpdate, graph),
              body,
              response: GraphInfo,
            },
            opts,
          ),
        ),
      ),

    delete: (
      graph: string,
      opts?: RequestOptions,
    ): Effect.Effect<GraphDeleted, SuperalignedError> =>
      call(
        settings,
        {
          op: OPERATIONS.graphsDelete,
          path: graphPathOf(OPERATIONS.graphsDelete, graph),
          response: GraphDeleted,
        },
        opts,
      ),

    stats: (graph: string, opts?: RequestOptions): Effect.Effect<GraphStats, SuperalignedError> =>
      call(
        settings,
        {
          op: OPERATIONS.graphsStats,
          path: graphPathOf(OPERATIONS.graphsStats, graph),
          response: GraphStats,
        },
        opts,
      ),

    gc: (
      graph: string,
      input: GraphGcRequest = {},
      opts?: RequestOptions,
    ): Effect.Effect<GraphGcResponse, SuperalignedError> =>
      validated(GraphGcRequest, input, 'gc request').pipe(
        Effect.flatMap((body) =>
          call(
            settings,
            {
              op: OPERATIONS.graphsGc,
              path: graphPathOf(OPERATIONS.graphsGc, graph),
              body,
              response: GraphGcResponse,
            },
            opts,
          ),
        ),
      ),

    apply: (
      graph: string,
      input: ApplyBatchRequest,
      opts?: RequestOptions,
    ): Effect.Effect<ApplyBatchResponse, SuperalignedError> =>
      validated(ApplyBatchRequest, input, 'apply batch').pipe(
        Effect.flatMap((body) =>
          call(
            settings,
            {
              op: OPERATIONS.graphsApply,
              path: graphPathOf(OPERATIONS.graphsApply, graph),
              body,
              response: ApplyBatchResponse,
            },
            opts,
          ),
        ),
      ),

    query: (
      graph: string,
      input: NodeQueryRequest,
      opts?: RequestOptions,
    ): Effect.Effect<NodeList, SuperalignedError> =>
      validated(NodeQueryRequest, input, 'node query').pipe(
        Effect.flatMap((body) =>
          call(
            settings,
            {
              op: OPERATIONS.graphsQuery,
              path: graphPathOf(OPERATIONS.graphsQuery, graph),
              body,
              response: NodeList,
            },
            opts,
          ),
        ),
      ),

    traverse: (
      graph: string,
      input: GraphTraverseRequest,
      opts?: RequestOptions,
    ): Effect.Effect<GraphTraverseResponse, SuperalignedError> =>
      validated(GraphTraverseRequest, input, 'traverse request').pipe(
        Effect.flatMap((body) =>
          call(
            settings,
            {
              op: OPERATIONS.graphsTraverse,
              path: graphPathOf(OPERATIONS.graphsTraverse, graph),
              body,
              response: GraphTraverseResponse,
            },
            opts,
          ),
        ),
      ),

    recall: (
      graph: string,
      input: RecallRequest,
      opts?: RequestOptions,
    ): Effect.Effect<RecallResult, SuperalignedError> =>
      validated(RecallRequest, input, 'recall request').pipe(
        Effect.flatMap((body) =>
          call(
            settings,
            {
              op: OPERATIONS.graphsRecall,
              path: graphPathOf(OPERATIONS.graphsRecall, graph),
              body,
              response: RecallResult,
            },
            opts,
          ),
        ),
      ),

    nodes: {
      list: (
        graph: string,
        opts?: GraphNodeListOptions,
      ): Effect.Effect<NodeList, SuperalignedError> =>
        call(
          settings,
          {
            op: OPERATIONS.graphsNodesList,
            path: graphPathOf(OPERATIONS.graphsNodesList, graph),
            query: {
              type: opts?.type,
              revision: opts?.revision,
              as_of: opts?.as_of,
              limit: opts?.limit,
              offset: opts?.offset,
            },
            response: NodeList,
          },
          opts,
        ),

      get: (
        graph: string,
        id: string,
        opts?: GraphViewOptions,
      ): Effect.Effect<GraphNodeRecord, SuperalignedError> =>
        call(
          settings,
          {
            op: OPERATIONS.graphsNodesGet,
            path: graphPathOf(OPERATIONS.graphsNodesGet, graph, id),
            query: { revision: opts?.revision, as_of: opts?.as_of },
            response: GraphNodeRecord,
          },
          opts,
        ),

      erase: (
        graph: string,
        id: string,
        opts?: RequestOptions,
      ): Effect.Effect<NodeErased, SuperalignedError> =>
        call(
          settings,
          {
            op: OPERATIONS.graphsNodesErase,
            path: graphPathOf(OPERATIONS.graphsNodesErase, graph, id),
            response: NodeErased,
          },
          opts,
        ),
    },

    edges: {
      list: (
        graph: string,
        opts?: GraphEdgeListOptions,
      ): Effect.Effect<EdgeList, SuperalignedError> =>
        call(
          settings,
          {
            op: OPERATIONS.graphsEdgesList,
            path: graphPathOf(OPERATIONS.graphsEdgesList, graph),
            query: {
              type: opts?.type,
              from: opts?.from,
              to: opts?.to,
              revision: opts?.revision,
              as_of: opts?.as_of,
              limit: opts?.limit,
              offset: opts?.offset,
            },
            response: EdgeList,
          },
          opts,
        ),

      get: (
        graph: string,
        id: string,
        opts?: GraphViewOptions,
      ): Effect.Effect<GraphEdgeRecord, SuperalignedError> =>
        call(
          settings,
          {
            op: OPERATIONS.graphsEdgesGet,
            path: graphPathOf(OPERATIONS.graphsEdgesGet, graph, id),
            query: { revision: opts?.revision, as_of: opts?.as_of },
            response: GraphEdgeRecord,
          },
          opts,
        ),
    },

    search: {
      lexical: (
        graph: string,
        input: LexicalSearchRequest,
        opts?: RequestOptions,
      ): Effect.Effect<GraphSearchResponse, SuperalignedError> =>
        validated(LexicalSearchRequest, input, 'lexical search').pipe(
          Effect.flatMap((body) =>
            call(
              settings,
              {
                op: OPERATIONS.graphsSearchLexical,
                path: graphPathOf(OPERATIONS.graphsSearchLexical, graph),
                body,
                response: GraphSearchResponse,
              },
              opts,
            ),
          ),
        ),
    },

    ontology,

    events: {
      emit: (
        graph: string,
        input: EmitEventRequest,
        opts?: RequestOptions,
      ): Effect.Effect<EmitEventResponse, SuperalignedError> =>
        validated(EmitEventRequest, input, 'emit event').pipe(
          Effect.flatMap((body) =>
            call(
              settings,
              {
                op: OPERATIONS.graphsEventsEmit,
                path: graphPathOf(OPERATIONS.graphsEventsEmit, graph),
                body,
                response: EmitEventResponse,
              },
              opts,
            ),
          ),
        ),

      list: (
        graph: string,
        opts?: GraphEventListOptions,
      ): Effect.Effect<ListEventsResponse, SuperalignedError> =>
        call(
          settings,
          {
            op: OPERATIONS.graphsEventsList,
            path: graphPathOf(OPERATIONS.graphsEventsList, graph),
            query: {
              after: opts?.after,
              kind: typeof opts?.kind === 'string' ? opts.kind : opts?.kind?.join(','),
              workspace: opts?.workspace,
              target: opts?.target,
              limit: opts?.limit,
            },
            response: ListEventsResponse,
          },
          opts,
        ),
    },
  }
}
