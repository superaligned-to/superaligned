import { Schema } from 'effect'

export const Page = <S extends Schema.Constraint>(item: S) =>
  Schema.Struct({
    items: Schema.Array(item),
    nextCursor: Schema.NullOr(Schema.String),
    total: Schema.optionalKey(Schema.Int),
  })

export const StringPage = Schema.Struct({
  items: Schema.Array(Schema.String),
  nextCursor: Schema.NullOr(Schema.String),
  total: Schema.Int,
})
export type StringPage = typeof StringPage.Type

export const Importance = Schema.Struct({
  score: Schema.Number,
  level: Schema.String,
  reasons: Schema.optionalKey(Schema.Array(Schema.String)),
})
export type Importance = typeof Importance.Type

export const Health = Schema.Struct({
  ok: Schema.Boolean,
  alerts: Schema.optionalKey(
    Schema.Struct({
      problems: Schema.optionalKey(
        Schema.Array(
          Schema.Struct({
            at: Schema.String,
            level: Schema.String,
            message: Schema.String,
            fields: Schema.optionalKey(Schema.Record(Schema.String, Schema.Unknown)),
          }),
        ),
      ),
      providers: Schema.optionalKey(Schema.Record(Schema.String, Schema.Unknown)),
    }),
  ),
})
export type Health = typeof Health.Type
