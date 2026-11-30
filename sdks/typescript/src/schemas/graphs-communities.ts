import { Schema } from 'effect'

const nonNegative = Schema.Int.check(Schema.isGreaterThanOrEqualTo(0))

export const CommunityRunRequest = Schema.Struct({
  revision: Schema.optionalKey(nonNegative),
  projection: Schema.optionalKey(Schema.String),
  projection_version: Schema.optionalKey(nonNegative),
  resolution: Schema.optionalKey(Schema.Number),
  max_iterations: Schema.optionalKey(nonNegative),
  max_nodes: Schema.optionalKey(nonNegative),
  max_edges: Schema.optionalKey(nonNegative),
  seed: Schema.optionalKey(nonNegative),
})
export type CommunityRunRequest = typeof CommunityRunRequest.Type

export const CommunityLevelSummary = Schema.Struct({
  level: Schema.Int,
  community_count: Schema.Int,
  modularity: Schema.Number,
})
export type CommunityLevelSummary = typeof CommunityLevelSummary.Type

const run = {
  id: Schema.String,
  graph: Schema.String,
  run_key: Schema.String,
  revision: Schema.Int,
  projection: Schema.optionalKey(Schema.String),
  projection_version: Schema.optionalKey(Schema.Int),
  parameters: Schema.Record(Schema.String, Schema.Unknown),
  seed: Schema.Int,
  node_count: Schema.Int,
  edge_count: Schema.Int,
  level_count: Schema.Int,
  capped: Schema.Boolean,
  created_at: Schema.String,
  created_by: Schema.optionalKey(Schema.String),
}

export const CommunityRunRecord = Schema.Struct(run)
export type CommunityRunRecord = typeof CommunityRunRecord.Type

export const CommunityRunDetail = Schema.Struct({
  ...run,
  cached: Schema.optionalKey(Schema.Boolean),
  levels: Schema.Array(CommunityLevelSummary),
})
export type CommunityRunDetail = typeof CommunityRunDetail.Type

export const CommunityRunList = Schema.Struct({
  graph: Schema.String,
  runs: Schema.Array(CommunityRunRecord),
})
export type CommunityRunList = typeof CommunityRunList.Type

export const CommunityRunDeleted = Schema.Struct({
  graph: Schema.String,
  id: Schema.String,
  deleted: Schema.Boolean,
})
export type CommunityRunDeleted = typeof CommunityRunDeleted.Type

export const CommunityRunCancelled = Schema.Struct({
  graph: Schema.String,
  id: Schema.String,
  cancelled: Schema.Boolean,
})
export type CommunityRunCancelled = typeof CommunityRunCancelled.Type

export const CommunitySummaryItem = Schema.Struct({
  community_id: Schema.Int,
  size: Schema.Int,
  parent_community_id: Schema.optionalKey(Schema.Int),
})
export type CommunitySummaryItem = typeof CommunitySummaryItem.Type

export const CommunityLevelDetail = Schema.Struct({
  level: Schema.Int,
  community_count: Schema.Int,
  modularity: Schema.Number,
  communities: Schema.Array(CommunitySummaryItem),
})
export type CommunityLevelDetail = typeof CommunityLevelDetail.Type

export const CommunityRunLevelsResponse = Schema.Struct({
  graph: Schema.String,
  run_id: Schema.String,
  revision: Schema.Int,
  levels: Schema.Array(CommunityLevelDetail),
})
export type CommunityRunLevelsResponse = typeof CommunityRunLevelsResponse.Type

export const CommunityMemberRecord = Schema.Struct({
  level: Schema.Int,
  node_id: Schema.String,
  community_id: Schema.Int,
})
export type CommunityMemberRecord = typeof CommunityMemberRecord.Type

export const CommunityRunMembersResponse = Schema.Struct({
  graph: Schema.String,
  run_id: Schema.String,
  revision: Schema.Int,
  level: Schema.optionalKey(Schema.Int),
  members: Schema.Array(CommunityMemberRecord),
})
export type CommunityRunMembersResponse = typeof CommunityRunMembersResponse.Type

export const CommunityEvolutionRunRef = Schema.Struct({
  run_id: Schema.String,
  revision: Schema.Int,
  level: Schema.Int,
  community_count: Schema.Int,
  node_count: Schema.Int,
})
export type CommunityEvolutionRunRef = typeof CommunityEvolutionRunRef.Type

export const CommunityOverlapRecord = Schema.Struct({
  from_community: Schema.Int,
  to_community: Schema.Int,
  shared_nodes: Schema.Int,
  from_size: Schema.Int,
  to_size: Schema.Int,
  jaccard: Schema.Number,
})
export type CommunityOverlapRecord = typeof CommunityOverlapRecord.Type

export const CommunityEventRecord = Schema.Struct({
  kind: Schema.Literals(['continued', 'split', 'merged', 'born', 'dissolved']),
  from_communities: Schema.Array(Schema.Int),
  to_communities: Schema.Array(Schema.Int),
  shared_nodes: Schema.Int,
  jaccard: Schema.Number,
})
export type CommunityEventRecord = typeof CommunityEventRecord.Type

export const CommunityEvolutionResponse = Schema.Struct({
  graph: Schema.String,
  from: CommunityEvolutionRunRef,
  to: CommunityEvolutionRunRef,
  shared_node_count: Schema.Int,
  added_nodes: Schema.Array(Schema.String),
  removed_nodes: Schema.Array(Schema.String),
  overlaps: Schema.Array(CommunityOverlapRecord),
  events: Schema.Array(CommunityEventRecord),
})
export type CommunityEvolutionResponse = typeof CommunityEvolutionResponse.Type
