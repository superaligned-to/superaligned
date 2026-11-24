import { Schema } from 'effect'
import { Importance, Page } from './common.ts'

export const MemorySource = Schema.Struct({
  kind: Schema.optionalKey(Schema.String),
  id: Schema.optionalKey(Schema.String),
  url: Schema.optionalKey(Schema.String),
  title: Schema.optionalKey(Schema.String),
  author: Schema.optionalKey(Schema.String),
  channel: Schema.optionalKey(Schema.String),
  observedAt: Schema.optionalKey(Schema.String),
  quote: Schema.optionalKey(Schema.String.check(Schema.isMaxLength(2000))),
  turnId: Schema.optionalKey(Schema.String),
})
export type MemorySource = typeof MemorySource.Type

export const MemoryLink = Schema.Struct({
  kind: Schema.Literals(['supports', 'contradicts', 'elaborates', 'corrects', 'relation']),
  targetId: Schema.String,
  label: Schema.optionalKey(Schema.String.check(Schema.isMaxLength(64))),
  weight: Schema.optionalKey(
    Schema.Number.check(Schema.isGreaterThanOrEqualTo(0), Schema.isLessThanOrEqualTo(1)),
  ),
})
export type MemoryLink = typeof MemoryLink.Type

export const MemoryWrite = Schema.Struct({
  content: Schema.String,
  category: Schema.String,
  subject: Schema.optionalKey(Schema.String),
  sessionKey: Schema.optionalKey(Schema.String),
  entityRef: Schema.optionalKey(Schema.String),
  structuredAttributes: Schema.optionalKey(Schema.Record(Schema.String, Schema.String)),
  sources: Schema.optionalKey(Schema.Array(MemorySource).check(Schema.isMaxLength(20))),
  links: Schema.optionalKey(Schema.Array(MemoryLink).check(Schema.isMaxLength(50))),
  idempotencyKey: Schema.optionalKey(Schema.String),
})
export type MemoryWrite = typeof MemoryWrite.Type

export const MemoryAttributesPatch = Schema.Struct({
  structuredAttributes: Schema.Record(Schema.String, Schema.NullOr(Schema.String)),
})
export type MemoryAttributesPatch = typeof MemoryAttributesPatch.Type

export const MemoryLinksAdd = Schema.Struct({
  links: Schema.Array(MemoryLink).check(Schema.isMaxLength(50)),
})
export type MemoryLinksAdd = typeof MemoryLinksAdd.Type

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
    supersededBy: Schema.optionalKey(Schema.String),
    structuredAttributes: Schema.optionalKey(Schema.Record(Schema.String, Schema.Unknown)),
    sources: Schema.optionalKey(
      Schema.Array(
        Schema.Struct({
          kind: Schema.optionalKey(Schema.String),
          id: Schema.optionalKey(Schema.String),
          url: Schema.optionalKey(Schema.String),
          title: Schema.optionalKey(Schema.String),
          author: Schema.optionalKey(Schema.String),
          channel: Schema.optionalKey(Schema.String),
          observedAt: Schema.optionalKey(Schema.String),
          quote: Schema.optionalKey(Schema.String),
          turnId: Schema.optionalKey(Schema.String),
          sessionKey: Schema.optionalKey(Schema.String),
          charStart: Schema.optionalKey(Schema.Number),
          charEnd: Schema.optionalKey(Schema.Number),
        }),
      ),
    ),
    links: Schema.optionalKey(
      Schema.Array(
        Schema.Struct({
          kind: Schema.String,
          targetId: Schema.String,
          label: Schema.optionalKey(Schema.String),
          weight: Schema.optionalKey(Schema.Number),
        }),
      ),
    ),
    attributeEdits: Schema.optionalKey(
      Schema.Array(
        Schema.Struct({
          at: Schema.String,
          agent: Schema.optionalKey(Schema.String),
          set: Schema.Record(Schema.String, Schema.Unknown),
          removed: Schema.Array(Schema.String),
          previous: Schema.Record(Schema.String, Schema.Unknown),
        }),
      ),
    ),
    importance: Schema.optionalKey(Importance),
  }),
  locator: Schema.optionalKey(Schema.String),
  id: Schema.optionalKey(Schema.String),
})
export type MemoryFile = typeof MemoryFile.Type

export const MemoryForgotten = Schema.Struct({ forgotten: Schema.Boolean })
export type MemoryForgotten = typeof MemoryForgotten.Type
