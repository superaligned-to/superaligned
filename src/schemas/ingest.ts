import { Schema } from 'effect'

export const IngestItem = Schema.Struct({
  source: Schema.String.check(Schema.isMaxLength(128)),
  kind: Schema.Literals(['turn', 'document', 'fact', 'event']),
  payload: Schema.Record(Schema.String, Schema.Unknown),
  externalId: Schema.optionalKey(Schema.String.check(Schema.isMaxLength(256))),
  at: Schema.optionalKey(Schema.String),
  session: Schema.optionalKey(Schema.String),
  actor: Schema.optionalKey(Schema.String),
})
export type IngestItem = typeof IngestItem.Type

export const IngestBatch = Schema.Struct({
  items: Schema.Array(IngestItem).check(Schema.isMinLength(1)),
})
export type IngestBatch = typeof IngestBatch.Type

export const IngestResult = Schema.Struct({
  results: Schema.Array(
    Schema.Struct({
      index: Schema.Int,
      status: Schema.Literals(['accepted', 'duplicate', 'rejected']),
      id: Schema.optionalKey(Schema.Int),
      reason: Schema.optionalKey(Schema.String),
    }),
  ),
  accepted: Schema.Int,
  duplicate: Schema.Int,
  rejected: Schema.Int,
  depth: Schema.Int,
  credit: Schema.Int,
})
export type IngestResult = typeof IngestResult.Type
