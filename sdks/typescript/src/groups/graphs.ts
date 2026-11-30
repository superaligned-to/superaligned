import { Effect } from 'effect'
import type { RequestOptions, Settings } from '../config.ts'
import type { BfmError } from '../errors.ts'
import { OPERATIONS } from '../operations.ts'
import {
  CreateGraphRequest,
  EdgeList,
  GraphDeleted,
  GraphEdgeRecord,
  GraphInfo,
  GraphList,
  GraphNodeRecord,
  GraphPageRankRequest,
  GraphPageRankResponse,
  GraphPathRequest,
  GraphPathResponse,
  GraphSearchResponse,
  GraphTraverseRequest,
  GraphTraverseResponse,
  HybridSearchRequest,
  LexicalSearchRequest,
  MutateBatchRequest,
  MutateBatchResponse,
  NodeErased,
  NodeList,
  NodeQueryRequest,
  OntologyDocument,
  OntologyImportOutcome,
  ProjectionDeleted,
  ProjectionList,
  ProjectionRecord,
  ProjectionVersions,
  PutProjectionRequest,
  PutVectorRequest,
  PutVectorResponse,
  ResolvedProjection,
  VectorSearchRequest,
  VectorSearchResponse,
} from '../schemas/index.ts'
import { call, graphPathOf, validated } from '../transport.ts'
import { communities } from './communities.ts'

export interface GraphViewOptions extends RequestOptions {
  readonly revision?: number
  readonly as_of?: string
}

export interface GraphNodeListOptions extends GraphViewOptions {
  readonly type?: string
  readonly limit?: number
}

export interface GraphEdgeListOptions extends GraphViewOptions {
  readonly type?: string
  readonly from?: string
  readonly to?: string
  readonly limit?: number
}

export interface OntologyExportOptions extends RequestOptions {
  readonly revision?: number
}

export interface ProjectionGetOptions extends RequestOptions {
  readonly version?: number
}

export interface ProjectionResolveOptions extends ProjectionGetOptions {
  readonly revision?: number
}

export interface OntologyGroup {
  export(graph: string, opts?: OntologyExportOptions): Effect.Effect<OntologyDocument, BfmError>
  import(
    graph: string,
    input: OntologyDocument,
    opts?: RequestOptions,
  ): Effect.Effect<OntologyImportOutcome, BfmError>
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
    list: (opts?: RequestOptions): Effect.Effect<GraphList, BfmError> =>
      call(settings, { op: OPERATIONS.graphsList, response: GraphList }, opts),

    create: (
      input: CreateGraphRequest,
      opts?: RequestOptions,
    ): Effect.Effect<GraphInfo, BfmError> =>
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

    get: (graph: string, opts?: RequestOptions): Effect.Effect<GraphInfo, BfmError> =>
      call(
        settings,
        {
          op: OPERATIONS.graphsGet,
          path: graphPathOf(OPERATIONS.graphsGet, graph),
          response: GraphInfo,
        },
        opts,
      ),

    delete: (graph: string, opts?: RequestOptions): Effect.Effect<GraphDeleted, BfmError> =>
      call(
        settings,
        {
          op: OPERATIONS.graphsDelete,
          path: graphPathOf(OPERATIONS.graphsDelete, graph),
          response: GraphDeleted,
        },
        opts,
      ),

    mutate: (
      graph: string,
      input: MutateBatchRequest,
      opts?: RequestOptions,
    ): Effect.Effect<MutateBatchResponse, BfmError> =>
      validated(MutateBatchRequest, input, 'mutate batch').pipe(
        Effect.flatMap((body) =>
          call(
            settings,
            {
              op: OPERATIONS.graphsMutate,
              path: graphPathOf(OPERATIONS.graphsMutate, graph),
              body,
              response: MutateBatchResponse,
            },
            opts,
          ),
        ),
      ),

    query: (
      graph: string,
      input: NodeQueryRequest,
      opts?: RequestOptions,
    ): Effect.Effect<NodeList, BfmError> =>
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
    ): Effect.Effect<GraphTraverseResponse, BfmError> =>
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

    paths: (
      graph: string,
      input: GraphPathRequest,
      opts?: RequestOptions,
    ): Effect.Effect<GraphPathResponse, BfmError> =>
      validated(GraphPathRequest, input, 'path request').pipe(
        Effect.flatMap((body) =>
          call(
            settings,
            {
              op: OPERATIONS.graphsPaths,
              path: graphPathOf(OPERATIONS.graphsPaths, graph),
              body,
              response: GraphPathResponse,
            },
            opts,
          ),
        ),
      ),

    pagerank: (
      graph: string,
      input: GraphPageRankRequest,
      opts?: RequestOptions,
    ): Effect.Effect<GraphPageRankResponse, BfmError> =>
      validated(GraphPageRankRequest, input, 'pagerank request').pipe(
        Effect.flatMap((body) =>
          call(
            settings,
            {
              op: OPERATIONS.graphsPagerank,
              path: graphPathOf(OPERATIONS.graphsPagerank, graph),
              body,
              response: GraphPageRankResponse,
            },
            opts,
          ),
        ),
      ),

    nodes: {
      list: (graph: string, opts?: GraphNodeListOptions): Effect.Effect<NodeList, BfmError> =>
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
            },
            response: NodeList,
          },
          opts,
        ),

      get: (
        graph: string,
        id: string,
        opts?: GraphViewOptions,
      ): Effect.Effect<GraphNodeRecord, BfmError> =>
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
      ): Effect.Effect<NodeErased, BfmError> =>
        call(
          settings,
          {
            op: OPERATIONS.graphsNodesErase,
            path: graphPathOf(OPERATIONS.graphsNodesErase, graph, id),
            response: NodeErased,
          },
          opts,
        ),

      putVector: (
        graph: string,
        id: string,
        input: PutVectorRequest,
        opts?: RequestOptions,
      ): Effect.Effect<PutVectorResponse, BfmError> =>
        validated(PutVectorRequest, input, 'put vector request').pipe(
          Effect.flatMap((body) =>
            call(
              settings,
              {
                op: OPERATIONS.graphsNodesPutVector,
                path: graphPathOf(OPERATIONS.graphsNodesPutVector, graph, id),
                body,
                response: PutVectorResponse,
              },
              opts,
            ),
          ),
        ),
    },

    edges: {
      list: (graph: string, opts?: GraphEdgeListOptions): Effect.Effect<EdgeList, BfmError> =>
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
            },
            response: EdgeList,
          },
          opts,
        ),

      get: (
        graph: string,
        id: string,
        opts?: GraphViewOptions,
      ): Effect.Effect<GraphEdgeRecord, BfmError> =>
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

    vectors: {
      search: (
        graph: string,
        input: VectorSearchRequest,
        opts?: RequestOptions,
      ): Effect.Effect<VectorSearchResponse, BfmError> =>
        validated(VectorSearchRequest, input, 'vector search').pipe(
          Effect.flatMap((body) =>
            call(
              settings,
              {
                op: OPERATIONS.graphsVectorsSearch,
                path: graphPathOf(OPERATIONS.graphsVectorsSearch, graph),
                body,
                response: VectorSearchResponse,
              },
              opts,
            ),
          ),
        ),
    },

    search: {
      lexical: (
        graph: string,
        input: LexicalSearchRequest,
        opts?: RequestOptions,
      ): Effect.Effect<GraphSearchResponse, BfmError> =>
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

      hybrid: (
        graph: string,
        input: HybridSearchRequest,
        opts?: RequestOptions,
      ): Effect.Effect<GraphSearchResponse, BfmError> =>
        validated(HybridSearchRequest, input, 'hybrid search').pipe(
          Effect.flatMap((body) =>
            call(
              settings,
              {
                op: OPERATIONS.graphsSearchHybrid,
                path: graphPathOf(OPERATIONS.graphsSearchHybrid, graph),
                body,
                response: GraphSearchResponse,
              },
              opts,
            ),
          ),
        ),
    },

    ontology,

    communities: communities(settings),

    projections: {
      list: (graph: string, opts?: RequestOptions): Effect.Effect<ProjectionList, BfmError> =>
        call(
          settings,
          {
            op: OPERATIONS.graphsProjectionsList,
            path: graphPathOf(OPERATIONS.graphsProjectionsList, graph),
            response: ProjectionList,
          },
          opts,
        ),

      put: (
        graph: string,
        id: string,
        input: PutProjectionRequest,
        opts?: RequestOptions,
      ): Effect.Effect<ProjectionRecord, BfmError> =>
        validated(PutProjectionRequest, input, 'projection definition').pipe(
          Effect.flatMap((body) =>
            call(
              settings,
              {
                op: OPERATIONS.graphsProjectionsPut,
                path: graphPathOf(OPERATIONS.graphsProjectionsPut, graph, id),
                body,
                response: ProjectionRecord,
                accept: [200, 201],
              },
              opts,
            ),
          ),
        ),

      get: (
        graph: string,
        id: string,
        opts?: ProjectionGetOptions,
      ): Effect.Effect<ProjectionRecord, BfmError> =>
        call(
          settings,
          {
            op: OPERATIONS.graphsProjectionsGet,
            path: graphPathOf(OPERATIONS.graphsProjectionsGet, graph, id),
            query: { version: opts?.version },
            response: ProjectionRecord,
          },
          opts,
        ),

      delete: (
        graph: string,
        id: string,
        opts?: RequestOptions,
      ): Effect.Effect<ProjectionDeleted, BfmError> =>
        call(
          settings,
          {
            op: OPERATIONS.graphsProjectionsDelete,
            path: graphPathOf(OPERATIONS.graphsProjectionsDelete, graph, id),
            response: ProjectionDeleted,
          },
          opts,
        ),

      versions: (
        graph: string,
        id: string,
        opts?: RequestOptions,
      ): Effect.Effect<ProjectionVersions, BfmError> =>
        call(
          settings,
          {
            op: OPERATIONS.graphsProjectionsVersions,
            path: graphPathOf(OPERATIONS.graphsProjectionsVersions, graph, id),
            response: ProjectionVersions,
          },
          opts,
        ),

      resolve: (
        graph: string,
        id: string,
        opts?: ProjectionResolveOptions,
      ): Effect.Effect<ResolvedProjection, BfmError> =>
        call(
          settings,
          {
            op: OPERATIONS.graphsProjectionsResolve,
            path: graphPathOf(OPERATIONS.graphsProjectionsResolve, graph, id),
            query: { version: opts?.version, revision: opts?.revision },
            response: ResolvedProjection,
          },
          opts,
        ),
    },
  }
}
