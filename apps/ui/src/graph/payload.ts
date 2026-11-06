import { Schema } from "effect";

export const NodeKind = Schema.Literal("memory", "entity");

export type NodeKind = typeof NodeKind.Type;

export const EntitySubtype = Schema.Literal("person", "agent", "project", "company");

export type EntitySubtype = typeof EntitySubtype.Type;

export const RawNode = Schema.Struct({
  id: Schema.String,
  kind: NodeKind,
  subtype: Schema.optionalWith(EntitySubtype, { exact: true }),
  importance: Schema.Finite,
  content: Schema.optionalWith(Schema.String, { exact: true }),
  category: Schema.optionalWith(Schema.String, { exact: true }),
  created: Schema.optionalWith(Schema.String, { exact: true }),
  valid_at: Schema.optionalWith(Schema.String, { exact: true }),
  invalid_at: Schema.optionalWith(Schema.String, { exact: true }),
  // The graph endpoint preserves optional frontmatter JSON without coercing it.
  supersededBy: Schema.optionalWith(Schema.Unknown, { exact: true }),
  documentRef: Schema.optionalWith(Schema.Unknown, { exact: true }),
  tags: Schema.optionalWith(Schema.mutable(Schema.Array(Schema.Unknown)), { exact: true }),
  threadId: Schema.optionalWith(Schema.Unknown, { exact: true }),
});

export type RawNode = typeof RawNode.Type;

export const RawEdge = Schema.Struct({
  from: Schema.String,
  to: Schema.String,
  kind: Schema.String,
  weight: Schema.Finite,
  confidence: Schema.Finite,
});

export type RawEdge = typeof RawEdge.Type;

export const GraphPayload = Schema.Struct({
  namespace: Schema.String,
  version: Schema.String,
  earliest: Schema.optionalWith(Schema.String, { exact: true }),
  asOf: Schema.optionalWith(Schema.String, { exact: true }),
  nodes: Schema.mutable(Schema.Array(RawNode)),
  edges: Schema.mutable(Schema.Array(RawEdge)),
});

export type GraphPayload = typeof GraphPayload.Type;
