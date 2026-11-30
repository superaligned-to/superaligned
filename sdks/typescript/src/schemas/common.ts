import { Schema } from 'effect'

export const Page = <S extends Schema.Constraint>(item: S) =>
  Schema.Struct({
    items: Schema.Array(item),
    nextCursor: Schema.NullOr(Schema.String),
    total: Schema.optionalKey(Schema.Int),
  })

export const Health = Schema.Struct({
  ok: Schema.Boolean,
})
export type Health = typeof Health.Type
