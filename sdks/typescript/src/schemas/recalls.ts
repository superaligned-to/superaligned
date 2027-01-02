import { Schema } from 'effect'

const nonNegative = Schema.Int.check(Schema.isGreaterThanOrEqualTo(0))
const positive = Schema.Int.check(Schema.isGreaterThanOrEqualTo(1))
const unitInterval = Schema.Number.check(
  Schema.isGreaterThanOrEqualTo(0),
  Schema.isLessThanOrEqualTo(1),
)

export const RecallRequest = Schema.Struct({
  prompt: Schema.String,
  sessionKey: Schema.optionalKey(Schema.String),
  asOf: Schema.optionalKey(Schema.String),
  limit: Schema.optionalKey(nonNegative),
  budgetTokens: Schema.optionalKey(positive),
  maxHops: Schema.optionalKey(nonNegative),
  beamWidth: Schema.optionalKey(positive),
  maxNodes: Schema.optionalKey(positive),
  minScore: Schema.optionalKey(Schema.Number),
  hopDecay: Schema.optionalKey(Schema.Number),
  mmrLambda: Schema.optionalKey(Schema.Number),
  minRelevance: Schema.optionalKey(unitInterval),
  trace: Schema.optionalKey(Schema.Boolean),
  fullTrace: Schema.optionalKey(Schema.Boolean),
  includeDerived: Schema.optionalKey(Schema.Boolean),
  includeArchived: Schema.optionalKey(Schema.Boolean),
  includeCandidates: Schema.optionalKey(Schema.Boolean),
  excludeSameSession: Schema.optionalKey(Schema.Boolean),
  includeSource: Schema.optionalKey(Schema.Boolean),
  includeContext: Schema.optionalKey(Schema.Boolean),
  includePlaybooks: Schema.optionalKey(Schema.Boolean),
  withMemories: Schema.optionalKey(Schema.Boolean),
  workspace: Schema.optionalKey(Schema.String),
  strictWorkspace: Schema.optionalKey(Schema.Boolean),
  principal: Schema.optionalKey(Schema.String),
  agent: Schema.optionalKey(Schema.String),
  agentId: Schema.optionalKey(Schema.String),
  channels: Schema.optionalKey(Schema.Array(Schema.String)),
  contextTags: Schema.optionalKey(Schema.Record(Schema.String, Schema.String)),
  taskContext: Schema.optionalKey(Schema.Literals(['off', 'record', 'use'])),
})
export type RecallRequest = typeof RecallRequest.Type

export const ScoredId = Schema.Struct({
  id: Schema.String,
  score: Schema.Number,
  hops: Schema.optionalKey(Schema.Int),
  matchedWords: Schema.optionalKey(Schema.Int),
})
export type ScoredId = typeof ScoredId.Type

export const RecalledRelation = Schema.Struct({
  edge: Schema.String,
  target: Schema.String,
  targetLabel: Schema.optionalKey(Schema.String),
})
export type RecalledRelation = typeof RecalledRelation.Type

export const RecalledMemory = Schema.Struct({
  id: Schema.String,
  content: Schema.String,
  category: Schema.optionalKey(Schema.String),
  entityRef: Schema.optionalKey(Schema.String),
  workspace: Schema.optionalKey(Schema.String),
  scope: Schema.optionalKey(Schema.String),
  threadId: Schema.optionalKey(Schema.String),
  sourceSessions: Schema.optionalKey(Schema.Array(Schema.String)),
  agent: Schema.optionalKey(Schema.String),
  tags: Schema.optionalKey(Schema.Array(Schema.String)),
  relations: Schema.optionalKey(Schema.Array(RecalledRelation)),
  codePaths: Schema.optionalKey(Schema.Array(Schema.String)),
  codeSymbols: Schema.optionalKey(Schema.Array(Schema.String)),
  pinned: Schema.optionalKey(Schema.Boolean),
})
export type RecalledMemory = typeof RecalledMemory.Type

export const RecalledPlaybook = Schema.Struct({
  id: Schema.String,
  nodeType: Schema.String,
  name: Schema.String,
  lifecycle: Schema.String,
  staleReason: Schema.optionalKey(Schema.String),
  context: Schema.String,
})
export type RecalledPlaybook = typeof RecalledPlaybook.Type

export const RecallTelemetry = Schema.Struct({
  tokensInjected: nonNegative,
  filteredByThreshold: nonNegative,
  filteredByWorkspace: nonNegative,
  filteredByArchived: nonNegative,
  filteredByBudget: nonNegative,
  filteredBySimilarity: Schema.optionalKey(nonNegative),
  vectorUsed: Schema.optionalKey(Schema.Boolean),
  vectorDegraded: Schema.optionalKey(Schema.Boolean),
})
export type RecallTelemetry = typeof RecallTelemetry.Type

const scored = Schema.optionalKey(Schema.Array(ScoredId))

export const RecallResult = Schema.Struct({
  context: Schema.String,
  truncated: Schema.Boolean,
  includedMemories: Schema.Array(
    Schema.Struct({ id: Schema.String, locator: Schema.optionalKey(Schema.String) }),
  ),
  omitted: Schema.Array(Schema.Unknown),
  playbookIds: Schema.optionalKey(Schema.Array(Schema.String)),
  sameSessionIds: Schema.optionalKey(Schema.Array(Schema.String)),
  seedCount: Schema.optionalKey(Schema.Int),
  expandedCount: Schema.optionalKey(Schema.Int),
  telemetry: Schema.optionalKey(RecallTelemetry),
  trace: Schema.optionalKey(
    Schema.Struct({
      queryWords: Schema.optionalKey(Schema.Int),
      lexical: scored,
      merged: scored,
      walk: scored,
      dropped: Schema.optionalKey(Schema.Array(Schema.Unknown)),
      ranked: scored,
      selected: scored,
    }),
  ),
  settings: Schema.Struct({
    budgetTokens: Schema.optionalKey(Schema.Int),
    limit: Schema.optionalKey(Schema.Int),
    maxHops: Schema.optionalKey(Schema.Int),
    beamWidth: Schema.optionalKey(Schema.Int),
    minScore: Schema.optionalKey(Schema.Number),
    hopDecay: Schema.optionalKey(Schema.Number),
    mmrLambda: Schema.optionalKey(Schema.Number),
    minRelevance: Schema.optionalKey(Schema.Number),
    strictWorkspace: Schema.optionalKey(Schema.Boolean),
  }),
  memories: Schema.optionalKey(Schema.Array(RecalledMemory)),
  playbooks: Schema.optionalKey(Schema.Array(RecalledPlaybook)),
})
export type RecallResult = typeof RecallResult.Type
