export type NodeKind = "memory" | "entity";

/** The declared kinds an entity node can carry; absent means untyped. */
export type EntitySubtype = "person" | "agent" | "project" | "company";

export interface RawNode {
  id: string;
  kind: NodeKind;
  /** The derived kind of an entity node, when its refs declare one. */
  subtype?: EntitySubtype;
  importance: number;
  content?: string;
  category?: string;
  created?: string;
  valid_at?: string;
  invalid_at?: string;
  supersededBy?: string;
  documentRef?: string;
  /** Imported-document tags; absent when the record has none. */
  tags?: readonly string[];
  /** The session the memory was observed in; absent on imported facts. */
  threadId?: string;
  /** The cluster a tier view puts the node in; absent on a shared-scope payload. */
  namespace?: string;
  /** `<machine>/<harness>` on a private memory. */
  agent?: string;
}

export interface RawEdge {
  from: string;
  to: string;
  kind: string;
  weight: number;
  confidence: number;
}

export interface GraphPayload {
  namespace: string;
  /** The read set of a tier view, private first; absent on a shared-scope payload. */
  namespaces?: string[];
  version: string;
  /** The corpus's first record. The window starts here and never moves. */
  earliest?: string;
  /** Echoed back only when the request pinned an instant. */
  asOf?: string;
  nodes: RawNode[];
  edges: RawEdge[];
}

export interface SimNode extends RawNode {
  x: number;
  y: number;
  z: number;
}

