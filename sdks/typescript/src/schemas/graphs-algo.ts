import { Schema } from 'effect'

const nonNegative = Schema.Int.check(Schema.isGreaterThanOrEqualTo(0))
const positive = Schema.Int.check(Schema.isGreaterThanOrEqualTo(1))

export const GraphDirection = Schema.Literals(['outgoing', 'incoming', 'both'])
export type GraphDirection = typeof GraphDirection.Type

export const GraphSeedInput = Schema.Union([
  Schema.String,
  Schema.Struct({
    id: Schema.String,
    score: Schema.optionalKey(Schema.Number),
  }),
])
export type GraphSeedInput = typeof GraphSeedInput.Type

export const GraphTraverseRequest = Schema.Struct({
  seeds: Schema.Array(GraphSeedInput).check(Schema.isMinLength(1)),
  edge_types: Schema.optionalKey(Schema.Array(Schema.String)),
  edge_weights: Schema.optionalKey(Schema.Record(Schema.String, Schema.Number)),
  direction: Schema.optionalKey(GraphDirection),
  max_hops: Schema.optionalKey(nonNegative),
  beam_width: Schema.optionalKey(positive),
  min_score: Schema.optionalKey(Schema.Number.check(Schema.isGreaterThanOrEqualTo(0))),
  hop_decay: Schema.optionalKey(Schema.Number),
  max_nodes: Schema.optionalKey(positive),
  max_edges: Schema.optionalKey(positive),
  revision: Schema.optionalKey(nonNegative),
  as_of: Schema.optionalKey(Schema.String),
})
export type GraphTraverseRequest = typeof GraphTraverseRequest.Type

export const GraphTraversalHit = Schema.Struct({
  id: Schema.String,
  score: Schema.Number,
  hops: Schema.Int,
  via: Schema.optionalKey(Schema.String),
  from: Schema.optionalKey(Schema.String),
})
export type GraphTraversalHit = typeof GraphTraversalHit.Type

export const GraphTraversalTelemetry = Schema.Struct({
  deepest_hop: Schema.Int,
  exhausted: Schema.Boolean,
  nodes_visited: Schema.Int,
  edges_walked: Schema.Int,
  skipped_by_max_nodes: Schema.Int,
  capped_by_max_nodes: Schema.Int,
  stopped_by_max_edges: Schema.Boolean,
  culled_by_score: Schema.Array(Schema.Int),
  evicted_by_beam: Schema.Array(Schema.Int),
})
export type GraphTraversalTelemetry = typeof GraphTraversalTelemetry.Type

export const GraphTraverseResponse = Schema.Struct({
  graph: Schema.String,
  revision: Schema.Int,
  as_of: Schema.String,
  hits: Schema.Array(GraphTraversalHit),
  telemetry: GraphTraversalTelemetry,
})
export type GraphTraverseResponse = typeof GraphTraverseResponse.Type

export const GraphPathRequest = Schema.Struct({
  from: Schema.String,
  to: Schema.String,
  edge_types: Schema.optionalKey(Schema.Array(Schema.String)),
  edge_weights: Schema.optionalKey(Schema.Record(Schema.String, Schema.Number)),
  direction: Schema.optionalKey(GraphDirection),
  max_hops: Schema.optionalKey(nonNegative),
  max_nodes: Schema.optionalKey(positive),
  max_edges: Schema.optionalKey(positive),
  revision: Schema.optionalKey(nonNegative),
  as_of: Schema.optionalKey(Schema.String),
})
export type GraphPathRequest = typeof GraphPathRequest.Type

export const GraphPath = Schema.Struct({
  nodes: Schema.Array(Schema.String),
  via: Schema.Array(Schema.String),
  hops: Schema.Int,
  score: Schema.Number,
})
export type GraphPath = typeof GraphPath.Type

export const GraphPathResponse = Schema.Struct({
  graph: Schema.String,
  revision: Schema.Int,
  as_of: Schema.String,
  found: Schema.Boolean,
  path: Schema.optionalKey(GraphPath),
  reason: Schema.optionalKey(Schema.Literals(['unreachable', 'budget_spent'])),
})
export type GraphPathResponse = typeof GraphPathResponse.Type

export const GraphPageRankRequest = Schema.Struct({
  seeds: Schema.Array(GraphSeedInput).check(Schema.isMinLength(1)),
  edge_types: Schema.optionalKey(Schema.Array(Schema.String)),
  edge_weights: Schema.optionalKey(Schema.Record(Schema.String, Schema.Number)),
  direction: Schema.optionalKey(GraphDirection),
  damping: Schema.optionalKey(Schema.Number),
  tolerance: Schema.optionalKey(Schema.Number),
  max_iters: Schema.optionalKey(nonNegative),
  max_nodes: Schema.optionalKey(positive),
  max_edges: Schema.optionalKey(positive),
  limit: Schema.optionalKey(positive),
  revision: Schema.optionalKey(nonNegative),
  as_of: Schema.optionalKey(Schema.String),
})
export type GraphPageRankRequest = typeof GraphPageRankRequest.Type

export const GraphPageRankScore = Schema.Struct({
  id: Schema.String,
  score: Schema.Number,
})
export type GraphPageRankScore = typeof GraphPageRankScore.Type

export const GraphPageRankResponse = Schema.Struct({
  graph: Schema.String,
  revision: Schema.Int,
  as_of: Schema.String,
  iterations: Schema.Int,
  converged: Schema.Boolean,
  scores: Schema.Array(GraphPageRankScore),
})
export type GraphPageRankResponse = typeof GraphPageRankResponse.Type
