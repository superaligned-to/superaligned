import { Schema } from 'effect'

const nonNegative = Schema.Int.check(Schema.isGreaterThanOrEqualTo(0))
const positive = Schema.Int.check(Schema.isGreaterThanOrEqualTo(1))
const limitBounded = Schema.Int.check(
  Schema.isGreaterThanOrEqualTo(1),
  Schema.isLessThanOrEqualTo(1000),
)
const timeoutBounded = Schema.Int.check(
  Schema.isGreaterThanOrEqualTo(1),
  Schema.isLessThanOrEqualTo(30000),
)
const jsonObject = Schema.Record(Schema.String, Schema.Unknown)

export const GraphOntologyInit = Schema.Union([
  Schema.Literals(['default', 'none', 'metamodel']),
  Schema.Struct({
    graph: Schema.String,
    revision: Schema.optionalKey(nonNegative),
  }),
])
export type GraphOntologyInit = typeof GraphOntologyInit.Type

export const CreateGraphRequest = Schema.Struct({
  name: Schema.String,
  ontology: Schema.optionalKey(GraphOntologyInit),
})
export type CreateGraphRequest = typeof CreateGraphRequest.Type

export const GraphOntologyBinding = Schema.Struct({
  mode: Schema.Literals(['unset', 'none', 'metamodel', 'pinned']),
  graph: Schema.optionalKey(Schema.String),
  revision: Schema.optionalKey(Schema.Int),
})
export type GraphOntologyBinding = typeof GraphOntologyBinding.Type

export const GraphInfo = Schema.Struct({
  name: Schema.String,
  ontology: GraphOntologyBinding,
  revision: Schema.optionalKey(Schema.Int),
})
export type GraphInfo = typeof GraphInfo.Type

export const GraphList = Schema.Struct({
  graphs: Schema.Array(GraphInfo),
})
export type GraphList = typeof GraphList.Type

export const GraphDeleted = Schema.Struct({
  name: Schema.String,
  deleted: Schema.Boolean,
})
export type GraphDeleted = typeof GraphDeleted.Type

export const GraphNodeRecord = Schema.Struct({
  id: Schema.String,
  type: Schema.String,
  properties: jsonObject,
  content: Schema.optionalKey(Schema.String),
  valid_at: Schema.optionalKey(Schema.String),
  invalid_at: Schema.optionalKey(Schema.String),
  provenance: jsonObject,
})
export type GraphNodeRecord = typeof GraphNodeRecord.Type

export const NodeList = Schema.Struct({
  graph: Schema.String,
  revision: Schema.Int,
  nodes: Schema.Array(GraphNodeRecord),
})
export type NodeList = typeof NodeList.Type

export const NodeErased = Schema.Struct({
  id: Schema.String,
  erased: Schema.Boolean,
})
export type NodeErased = typeof NodeErased.Type

export const GraphEdgeRecord = Schema.Struct({
  id: Schema.String,
  type: Schema.String,
  from: Schema.String,
  to: Schema.String,
  properties: jsonObject,
  valid_at: Schema.optionalKey(Schema.String),
  invalid_at: Schema.optionalKey(Schema.String),
  provenance: jsonObject,
})
export type GraphEdgeRecord = typeof GraphEdgeRecord.Type

export const EdgeList = Schema.Struct({
  graph: Schema.String,
  revision: Schema.Int,
  edges: Schema.Array(GraphEdgeRecord),
})
export type EdgeList = typeof EdgeList.Type

export const MutateBatchRequest = Schema.Struct({
  idempotency_key: Schema.optionalKey(Schema.String),
  session_key: Schema.optionalKey(Schema.String),
  operations: Schema.Array(jsonObject).check(Schema.isMinLength(1)),
})
export type MutateBatchRequest = typeof MutateBatchRequest.Type

export const MutateBatchResponse = Schema.Struct({
  revision: Schema.Int,
  idempotent_replay: Schema.Boolean,
  results: Schema.Array(jsonObject),
})
export type MutateBatchResponse = typeof MutateBatchResponse.Type

export const PutVectorRequest = Schema.Struct({
  space: Schema.Struct({
    id: Schema.String,
    model: Schema.optionalKey(Schema.String),
    dimensions: Schema.optionalKey(positive),
    revision: Schema.optionalKey(Schema.String),
  }),
  vector: Schema.Array(Schema.Number).check(Schema.isMinLength(1)),
})
export type PutVectorRequest = typeof PutVectorRequest.Type

export const PutVectorResponse = Schema.Struct({
  id: Schema.String,
  space: Schema.String,
  dimensions: Schema.Int,
})
export type PutVectorResponse = typeof PutVectorResponse.Type

export const VectorSearchRequest = Schema.Struct({
  text: Schema.optionalKey(Schema.String),
  space: Schema.optionalKey(Schema.String),
  vector: Schema.optionalKey(Schema.Array(Schema.Number)),
  as_of: Schema.optionalKey(Schema.String),
  revision: Schema.optionalKey(nonNegative),
  limit: Schema.optionalKey(limitBounded),
  timeout_ms: Schema.optionalKey(timeoutBounded),
})
export type VectorSearchRequest = typeof VectorSearchRequest.Type

export const LexicalSearchRequest = Schema.Struct({
  text: Schema.String,
  as_of: Schema.optionalKey(Schema.String),
  revision: Schema.optionalKey(nonNegative),
  limit: Schema.optionalKey(limitBounded),
  timeout_ms: Schema.optionalKey(timeoutBounded),
})
export type LexicalSearchRequest = typeof LexicalSearchRequest.Type

export const HybridSearchRequest = Schema.Struct({
  text: Schema.String,
  space: Schema.optionalKey(Schema.String),
  vector: Schema.optionalKey(Schema.Array(Schema.Number)),
  weights: Schema.optionalKey(
    Schema.Struct({
      lexical: Schema.optionalKey(Schema.Number.check(Schema.isGreaterThanOrEqualTo(0))),
      vector: Schema.optionalKey(Schema.Number.check(Schema.isGreaterThanOrEqualTo(0))),
    }),
  ),
  as_of: Schema.optionalKey(Schema.String),
  revision: Schema.optionalKey(nonNegative),
  limit: Schema.optionalKey(limitBounded),
  timeout_ms: Schema.optionalKey(timeoutBounded),
})
export type HybridSearchRequest = typeof HybridSearchRequest.Type

export const GraphSearchHit = Schema.Struct({
  id: Schema.String,
  type: Schema.String,
  score: Schema.Number,
  lexical_rank: Schema.optionalKey(positive),
  vector_rank: Schema.optionalKey(positive),
  node: GraphNodeRecord,
})
export type GraphSearchHit = typeof GraphSearchHit.Type

export const VectorSearchResponse = Schema.Struct({
  graph: Schema.String,
  revision: Schema.Int,
  space: Schema.String,
  hits: Schema.Array(GraphSearchHit),
  degraded: Schema.Boolean,
  degraded_reason: Schema.optionalKey(Schema.String),
})
export type VectorSearchResponse = typeof VectorSearchResponse.Type

export const GraphSearchResponse = Schema.Struct({
  graph: Schema.String,
  revision: Schema.Int,
  space: Schema.optionalKey(Schema.String),
  hits: Schema.Array(GraphSearchHit),
  degraded: Schema.Boolean,
  degraded_reason: Schema.optionalKey(Schema.String),
})
export type GraphSearchResponse = typeof GraphSearchResponse.Type

export const NodeQueryRequest = Schema.Struct({
  type: Schema.optionalKey(Schema.String),
  where: Schema.optionalKey(jsonObject),
  order_by: Schema.optionalKey(Schema.String),
  order: Schema.optionalKey(Schema.Literals(['asc', 'desc'])),
  as_of: Schema.optionalKey(Schema.String),
  revision: Schema.optionalKey(nonNegative),
  limit: Schema.optionalKey(limitBounded),
  timeout_ms: Schema.optionalKey(timeoutBounded),
})
export type NodeQueryRequest = typeof NodeQueryRequest.Type

export const OntologyDocument = Schema.Struct({
  name: Schema.optionalKey(Schema.NullOr(Schema.String)),
  node_types: Schema.Array(jsonObject),
  edge_types: Schema.Array(jsonObject),
})
export type OntologyDocument = typeof OntologyDocument.Type

export const OntologyImportOutcome = Schema.Struct({
  graph: Schema.String,
  revision: Schema.Int,
  node_types: Schema.Int,
  edge_types: Schema.Int,
})
export type OntologyImportOutcome = typeof OntologyImportOutcome.Type

export const TemporalConstraint = Schema.Union([
  Schema.Struct({ kind: Schema.Literal('any') }),
  Schema.Struct({ kind: Schema.Literal('as_of'), at: Schema.String }),
  Schema.Struct({
    kind: Schema.Literal('within'),
    from: Schema.optionalKey(Schema.NullOr(Schema.String)),
    to: Schema.optionalKey(Schema.NullOr(Schema.String)),
  }),
])
export type TemporalConstraint = typeof TemporalConstraint.Type

export const ProjectionDefinitionInput = Schema.Struct({
  node_types: Schema.Array(Schema.String).check(Schema.isMinLength(1)),
  edge_types: Schema.optionalKey(Schema.Record(Schema.String, Schema.Number)),
  temporal: Schema.optionalKey(TemporalConstraint),
})
export type ProjectionDefinitionInput = typeof ProjectionDefinitionInput.Type

export const ProjectionDefinition = Schema.Struct({
  node_types: Schema.Array(Schema.String).check(Schema.isMinLength(1)),
  edge_types: Schema.Record(Schema.String, Schema.Number),
  temporal: TemporalConstraint,
})
export type ProjectionDefinition = typeof ProjectionDefinition.Type

export const PutProjectionRequest = Schema.Union([
  Schema.Struct({ definition: ProjectionDefinitionInput }),
  ProjectionDefinitionInput,
])
export type PutProjectionRequest = typeof PutProjectionRequest.Type

export const ProjectionRecord = Schema.Struct({
  name: Schema.String,
  version: Schema.Int,
  definition: ProjectionDefinition,
  deleted: Schema.optionalKey(Schema.Boolean),
  created_at: Schema.String,
  created_by: Schema.optionalKey(Schema.String),
})
export type ProjectionRecord = typeof ProjectionRecord.Type

export const ProjectionList = Schema.Struct({
  graph: Schema.String,
  projections: Schema.Array(ProjectionRecord),
})
export type ProjectionList = typeof ProjectionList.Type

export const ProjectionDeleted = Schema.Struct({
  name: Schema.String,
  deleted: Schema.Boolean,
})
export type ProjectionDeleted = typeof ProjectionDeleted.Type

export const ProjectionVersions = Schema.Struct({
  name: Schema.String,
  versions: Schema.Array(ProjectionRecord),
})
export type ProjectionVersions = typeof ProjectionVersions.Type

export const ProjectionSubgraphNode = Schema.Struct({
  id: Schema.String,
  type: Schema.String,
})
export type ProjectionSubgraphNode = typeof ProjectionSubgraphNode.Type

export const ProjectionSubgraphEdge = Schema.Struct({
  id: Schema.String,
  type: Schema.String,
  from: Schema.String,
  to: Schema.String,
  weight: Schema.Number,
})
export type ProjectionSubgraphEdge = typeof ProjectionSubgraphEdge.Type

export const ResolvedProjection = Schema.Struct({
  graph: Schema.String,
  projection: Schema.String,
  version: Schema.Int,
  revision: Schema.Int,
  digest: Schema.String,
  nodes: Schema.Array(ProjectionSubgraphNode),
  edges: Schema.Array(ProjectionSubgraphEdge),
})
export type ResolvedProjection = typeof ResolvedProjection.Type
