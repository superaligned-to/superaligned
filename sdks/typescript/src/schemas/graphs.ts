import { Effect, Schema } from 'effect'

const nonNegative = Schema.Int.check(Schema.isGreaterThanOrEqualTo(0))
const positive = Schema.Int.check(Schema.isGreaterThanOrEqualTo(1))
const limitBounded = Schema.Int.check(
  Schema.isGreaterThanOrEqualTo(1),
  Schema.isLessThanOrEqualTo(1000),
)
const offsetBounded = Schema.Int.check(
  Schema.isGreaterThanOrEqualTo(0),
  Schema.isLessThanOrEqualTo(1_000_000),
)
const timeoutBounded = Schema.Int.check(
  Schema.isGreaterThanOrEqualTo(1),
  Schema.isLessThanOrEqualTo(30000),
)
const jsonObject = Schema.Record(Schema.String, Schema.Unknown)
const countMap = Schema.Record(Schema.String, nonNegative)

export const GraphSchemaInit = Schema.Union([
  Schema.String,
  Schema.Struct({
    graph: Schema.String,
    revision: Schema.optionalKey(nonNegative),
  }),
])
export type GraphSchemaInit = typeof GraphSchemaInit.Type

export const GraphOntologyInit = GraphSchemaInit
export type GraphOntologyInit = GraphSchemaInit

export const CreateGraphRequest = Schema.Struct({
  name: Schema.String,
  schema: Schema.optionalKey(GraphSchemaInit),
  ontology: Schema.optionalKey(GraphSchemaInit),
})
export type CreateGraphRequest = typeof CreateGraphRequest.Type

export const GraphSchemaTarget = Schema.Union([
  Schema.String,
  Schema.Struct({
    graph: Schema.String,
    revision: Schema.optionalKey(nonNegative),
  }),
])
export type GraphSchemaTarget = typeof GraphSchemaTarget.Type

export const GraphOntologyTarget = GraphSchemaTarget
export type GraphOntologyTarget = GraphSchemaTarget

export const BindGraphSchemaRequest = Schema.Struct({
  schema: GraphSchemaTarget,
})
export type BindGraphSchemaRequest = typeof BindGraphSchemaRequest.Type

export const BindGraphOntologyRequest = Schema.Struct({
  ontology: GraphSchemaTarget,
})
export type BindGraphOntologyRequest = typeof BindGraphOntologyRequest.Type

export const GraphSchemaBinding = Schema.Struct({
  mode: Schema.Literals(['unset', 'none', 'metamodel', 'pinned']),
  graph: Schema.optionalKey(Schema.String),
  revision: Schema.optionalKey(Schema.Int),
})
export type GraphSchemaBinding = typeof GraphSchemaBinding.Type

export const GraphOntologyBinding = GraphSchemaBinding
export type GraphOntologyBinding = GraphSchemaBinding

export const UpdateGraphRequest = Schema.Struct({
  name: Schema.optionalKey(Schema.String),
  is_default: Schema.optionalKey(Schema.Boolean),
})
export type UpdateGraphRequest = typeof UpdateGraphRequest.Type

export const GraphInfo = Schema.Struct({
  name: Schema.String,
  schema: GraphSchemaBinding,
  ontology: GraphSchemaBinding,
  is_default: Schema.Boolean.pipe(Schema.withDecodingDefaultKey(Effect.succeed(false))),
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

export const GraphStats = Schema.Struct({
  graph: Schema.String,
  revision: nonNegative,
  schema: GraphSchemaBinding,
  ontology: GraphSchemaBinding,
  nodes: nonNegative,
  edges: nonNegative,
  untyped_nodes: nonNegative,
  node_types: countMap,
  edge_types: countMap,
  agents: Schema.optionalKey(countMap),
  node_statuses: Schema.optionalKey(countMap),
})
export type GraphStats = typeof GraphStats.Type

export const GraphGcRequest = Schema.Struct({
  dry_run: Schema.optionalKey(Schema.Boolean),
})
export type GraphGcRequest = typeof GraphGcRequest.Type

export const GraphGcResponse = Schema.Struct({
  graph: Schema.String,
  dry_run: Schema.Boolean,
  revision: nonNegative,
  orphan_turns_pruned: nonNegative,
  co_occurs_edges_removed: nonNegative,
  duplicate_nodes_merged: nonNegative,
  prefixed_nodes_normalized: nonNegative,
  edges_rewired: nonNegative,
  edges_deduplicated: nonNegative,
  memories_promoted: nonNegative.pipe(Schema.withDecodingDefaultKey(Effect.succeed(0))),
  empty_memories_closed: nonNegative.pipe(Schema.withDecodingDefaultKey(Effect.succeed(0))),
})
export type GraphGcResponse = typeof GraphGcResponse.Type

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
  has_more: Schema.optionalKey(Schema.Boolean),
  next_offset: Schema.optionalKey(nonNegative),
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
  has_more: Schema.optionalKey(Schema.Boolean),
  next_offset: Schema.optionalKey(nonNegative),
})
export type EdgeList = typeof EdgeList.Type

export const ApplyBatchRequest = Schema.Struct({
  idempotency_key: Schema.optionalKey(Schema.String),
  session_key: Schema.optionalKey(Schema.String),
  agent: Schema.optionalKey(Schema.String),
  operations: Schema.Array(jsonObject).check(Schema.isMinLength(1)),
})
export type ApplyBatchRequest = typeof ApplyBatchRequest.Type

export const ApplyBatchResponse = Schema.Struct({
  revision: Schema.Int,
  idempotent_replay: Schema.Boolean,
  results: Schema.Array(jsonObject),
})
export type ApplyBatchResponse = typeof ApplyBatchResponse.Type

export const LexicalSearchRequest = Schema.Struct({
  text: Schema.String,
  as_of: Schema.optionalKey(Schema.String),
  revision: Schema.optionalKey(nonNegative),
  limit: Schema.optionalKey(limitBounded),
  offset: Schema.optionalKey(offsetBounded),
  timeout_ms: Schema.optionalKey(timeoutBounded),
  taskContext: Schema.optionalKey(Schema.Literals(['off', 'use'])),
  sessionKey: Schema.optionalKey(Schema.String),
  workspace: Schema.optionalKey(Schema.String),
})
export type LexicalSearchRequest = typeof LexicalSearchRequest.Type

export const GraphSearchHit = Schema.Struct({
  id: Schema.String,
  type: Schema.String,
  score: Schema.Number,
  lexical_rank: Schema.optionalKey(positive),
  node: GraphNodeRecord,
})
export type GraphSearchHit = typeof GraphSearchHit.Type

export const GraphSearchResponse = Schema.Struct({
  graph: Schema.String,
  revision: Schema.Int,
  hits: Schema.Array(GraphSearchHit),
  has_more: Schema.optionalKey(Schema.Boolean),
  next_offset: Schema.optionalKey(nonNegative),
})
export type GraphSearchResponse = typeof GraphSearchResponse.Type

export const NodeQueryRequest = Schema.Struct({
  type: Schema.optionalKey(Schema.String),
  where: Schema.optionalKey(jsonObject),
  order_by: Schema.optionalKey(Schema.String),
  order: Schema.optionalKey(Schema.Literals(['asc', 'desc'])),
  replaced: Schema.optionalKey(Schema.Boolean),
  as_of: Schema.optionalKey(Schema.String),
  revision: Schema.optionalKey(nonNegative),
  limit: Schema.optionalKey(limitBounded),
  offset: Schema.optionalKey(offsetBounded),
  timeout_ms: Schema.optionalKey(timeoutBounded),
})
export type NodeQueryRequest = typeof NodeQueryRequest.Type

export const SchemaDocument = Schema.Struct({
  name: Schema.optionalKey(Schema.NullOr(Schema.String)),
  node_types: Schema.Array(jsonObject),
  edge_types: Schema.Array(jsonObject),
  channels: Schema.optionalKey(Schema.Array(jsonObject)),
  rules: Schema.optionalKey(Schema.Array(jsonObject)),
  lifecycle_rules: Schema.optionalKey(Schema.Array(jsonObject)),
  signals: Schema.optionalKey(Schema.Array(jsonObject)),
})
export type SchemaDocument = typeof SchemaDocument.Type

export const OntologyDocument = SchemaDocument
export type OntologyDocument = SchemaDocument

export const SchemaImportOutcome = Schema.Struct({
  graph: Schema.String,
  revision: Schema.Int,
  node_types: Schema.Int,
  edge_types: Schema.Int,
})
export type SchemaImportOutcome = typeof SchemaImportOutcome.Type

export const OntologyImportOutcome = SchemaImportOutcome
export type OntologyImportOutcome = SchemaImportOutcome

export const GraphEventRecord = Schema.Struct({
  id: positive,
  at: Schema.String,
  kind: Schema.String,
  actor: Schema.String,
  agent: Schema.optionalKey(Schema.String),
  sessionKey: Schema.optionalKey(Schema.String),
  workspace: Schema.optionalKey(Schema.String),
  targets: Schema.Array(Schema.String),
  payload: jsonObject,
})
export type GraphEventRecord = typeof GraphEventRecord.Type

export const EmitEventRequest = Schema.Struct({
  kind: Schema.String,
  targets: Schema.optionalKey(Schema.Array(Schema.String)),
  targetId: Schema.optionalKey(Schema.String),
  itemId: Schema.optionalKey(Schema.String),
  agent: Schema.optionalKey(Schema.String),
  sessionKey: Schema.optionalKey(Schema.String),
  workspace: Schema.optionalKey(Schema.String),
  payload: Schema.optionalKey(jsonObject),
})
export type EmitEventRequest = typeof EmitEventRequest.Type

export const EmitEventResponse = Schema.Struct({
  event: GraphEventRecord,
  updatedNodes: Schema.Array(Schema.String),
})
export type EmitEventResponse = typeof EmitEventResponse.Type

export const ListEventsResponse = Schema.Struct({
  graph: Schema.String,
  events: Schema.Array(GraphEventRecord),
  nextCursor: nonNegative,
})
export type ListEventsResponse = typeof ListEventsResponse.Type
