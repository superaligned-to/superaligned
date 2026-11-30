import { Schema } from 'effect'

const nonNegative = Schema.Int.check(Schema.isGreaterThanOrEqualTo(0))
const positive = Schema.Int.check(Schema.isGreaterThanOrEqualTo(1))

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
  semanticBudgetMs: Schema.optionalKey(
    Schema.Int.check(Schema.isGreaterThanOrEqualTo(1), Schema.isLessThanOrEqualTo(30000)),
  ),
  trace: Schema.optionalKey(Schema.Boolean),
  includeDerived: Schema.optionalKey(Schema.Boolean),
  includeSource: Schema.optionalKey(Schema.Boolean),
  withMemories: Schema.optionalKey(Schema.Boolean),
  abstain: Schema.optionalKey(Schema.Boolean),
})
export type RecallRequest = typeof RecallRequest.Type

export const ScoredId = Schema.Struct({
  id: Schema.String,
  score: Schema.Number,
  hops: Schema.optionalKey(Schema.Int),
})
export type ScoredId = typeof ScoredId.Type

const scored = Schema.optionalKey(Schema.Array(ScoredId))

export const RecallResult = Schema.Struct({
  context: Schema.String,
  truncated: Schema.Boolean,
  includedMemories: Schema.Array(
    Schema.Struct({ id: Schema.String, locator: Schema.optionalKey(Schema.String) }),
  ),
  omitted: Schema.Array(Schema.Unknown),
  degraded: Schema.Boolean,
  seedCount: Schema.optionalKey(Schema.Int),
  expandedCount: Schema.optionalKey(Schema.Int),
  trace: Schema.optionalKey(
    Schema.Struct({
      lexical: scored,
      vector: scored,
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
  }),
  memories: Schema.optionalKey(
    Schema.Array(Schema.Struct({ id: Schema.String, content: Schema.String })),
  ),
})
export type RecallResult = typeof RecallResult.Type
