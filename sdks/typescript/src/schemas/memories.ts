import { Schema } from 'effect'
import { Importance, Page } from './common.ts'

export const MemoryWrite = Schema.Struct({
  content: Schema.String,
  category: Schema.String,
  subject: Schema.optionalKey(Schema.String),
  sessionKey: Schema.optionalKey(Schema.String),
  entityRef: Schema.optionalKey(Schema.String),
  structuredAttributes: Schema.optionalKey(Schema.Record(Schema.String, Schema.String)),
  idempotencyKey: Schema.optionalKey(Schema.String),
})
export type MemoryWrite = typeof MemoryWrite.Type

export const MemoryWritten = Schema.Struct({
  id: Schema.NullOr(Schema.String),
  duplicate: Schema.Boolean,
})
export type MemoryWritten = typeof MemoryWritten.Type

export const MemoryListItem = Schema.Struct({
  id: Schema.String,
  content: Schema.String,
  title: Schema.optionalKey(Schema.String),
  namespace: Schema.optionalKey(Schema.String),
  kind: Schema.optionalKey(Schema.String),
  category: Schema.optionalKey(Schema.String),
  importance: Schema.optionalKey(Schema.Union([Schema.Number, Importance])),
  created: Schema.optionalKey(Schema.String),
})
export type MemoryListItem = typeof MemoryListItem.Type

export const MemoryList = Page(MemoryListItem)
export type MemoryList = typeof MemoryList.Type

export const MemorySearchItem = Schema.Struct({
  id: Schema.String,
  content: Schema.String,
  category: Schema.optionalKey(Schema.String),
  subject: Schema.optionalKey(Schema.String),
  threadId: Schema.optionalKey(Schema.String),
  entityRef: Schema.optionalKey(Schema.String),
  namespace: Schema.optionalKey(Schema.String),
  created: Schema.optionalKey(Schema.String),
  observedAt: Schema.optionalKey(Schema.String),
  source: Schema.optionalKey(Schema.String),
  tags: Schema.optionalKey(Schema.Array(Schema.String)),
  importance: Schema.optionalKey(Importance),
})
export type MemorySearchItem = typeof MemorySearchItem.Type

export const MemorySearchPage = Schema.Struct({
  items: Schema.Array(MemorySearchItem),
  nextCursor: Schema.NullOr(Schema.String),
  total: Schema.Int,
  limit: Schema.Int,
})
export type MemorySearchPage = typeof MemorySearchPage.Type

export const MemoryFile = Schema.Struct({
  content: Schema.String,
  frontmatter: Schema.Struct({
    id: Schema.optionalKey(Schema.String),
    category: Schema.optionalKey(Schema.String),
    namespace: Schema.optionalKey(Schema.String),
    created: Schema.optionalKey(Schema.String),
    updated: Schema.optionalKey(Schema.String),
    observedAt: Schema.optionalKey(Schema.String),
    status: Schema.optionalKey(Schema.String),
    source: Schema.optionalKey(Schema.String),
    threadId: Schema.optionalKey(Schema.String),
    importance: Schema.optionalKey(Importance),
  }),
  locator: Schema.optionalKey(Schema.String),
  id: Schema.optionalKey(Schema.String),
})
export type MemoryFile = typeof MemoryFile.Type

export const MemoryForgotten = Schema.Struct({ forgotten: Schema.Boolean })
export type MemoryForgotten = typeof MemoryForgotten.Type
