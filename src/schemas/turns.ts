import { Schema } from 'effect'

export const TurnRequest = Schema.Struct({
  sessionKey: Schema.String,
  role: Schema.Literals(['user', 'assistant']),
  content: Schema.String,
  flush: Schema.optionalKey(Schema.Boolean),
  observedAt: Schema.optionalKey(Schema.String),
  turnId: Schema.optionalKey(Schema.String),
})
export type TurnRequest = typeof TurnRequest.Type

export const TurnResult = Schema.Struct({ extracted: Schema.Int })
export type TurnResult = typeof TurnResult.Type
