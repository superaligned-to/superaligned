# Document import

How "save this document in memory" works, and what has to exist for it to.

Written as a proposal. Everything marked **today** already works. Everything
marked **missing** does not exist yet.

## What the operator says

> save this document in memory

The agent reads the file, turns it into memories, and stores them. Recall then
answers questions about the document the same way it answers questions about a
conversation.

Nothing about this is automatic. The hooks record conversation turns; a document
is not a turn. Import is an act the agent carries out on request.

## The shape of the data

```mermaid
erDiagram
    NAMESPACE ||--o{ MEMORY : holds
    DOCUMENT ||--o{ CHUNK : "split into"
    CHUNK ||--o{ MEMORY : "extracted into"
    DOCUMENT ||--o{ MEMORY : "is the source of"
    MEMORY }o--o| ENTITY : "is about"
    MEMORY ||--o{ EDGE : "reaches"
    MEMORY |o--o| MEMORY : supersedes

    DOCUMENT {
        string slug PK "superalignment"
        string path "docs/superalignment.md"
        string title
        string contentHash "detects a revision"
        string importedAt
    }
    CHUNK {
        int index
        string text "never stored"
        string hash "the idempotency key"
    }
    MEMORY {
        string id PK
        string content
        string category "fact, decision, principle, ..."
        string namespace FK
        string entityRef FK
        string source "observe, write, import"
        string created
        string valid_at
        string invalid_at
        string supersededBy FK
    }
    ENTITY {
        string ref PK "a join point, not a claim"
    }
    EDGE {
        string from FK
        string to FK
        string kind "about, supports, contradicts, ..."
        float confidence
    }
```

`CHUNK` is transient. It exists while the import runs and is never written. Its
hash is kept only as the idempotency key on the memory it produced.

`DOCUMENT` is the part that does not exist. Everything else is the corpus as it
stands.

## Two ways in, both live today

### Server-side extraction

`turn_observe` takes one turn. Feed the document as turns under a shared
`sessionKey`, then set `flush` on the last one.

The server buffers, runs its extraction prompt, dedupes against what is already
stored, and persists. It is the same pipeline a conversation goes through.

The agent does not choose the category or the entity. The extraction model does.

### Agent-side extraction

`memory_write` stores one memory and skips extraction. The agent decides
what the claims are, what each one is, and what it is about.

| | turn_observe | memory_write |
|---|---|---|
| who extracts | the server's model | the agent |
| category and entityRef | chosen for you | yours to set |
| repeat-safe key | none | `idempotencyKey` |
| judge runs | yes | no |
| calls per document | one per chunk | one per claim |

For a document, prefer `memory_write`. The agent is already an extraction model, and
`idempotencyKey` is what makes a re-import safe.

## The flow

```mermaid
sequenceDiagram
    actor Operator
    participant Agent
    participant MCP as memory MCP
    participant Store

    Operator->>Agent: save superalignment.md
    Agent->>Agent: read and split into chunks
    Agent->>Agent: derive atomic claims
    loop per claim
        Agent->>MCP: memory_write(content, category, entityRef, idempotencyKey)
        MCP->>Store: dedupe, then persist
    end
    Agent->>Operator: 14 memories under entity "superalignment"
    Note over Store: the graph rebuilds itself;<br/>edges are derived, not written
```

Edges are never written. `buildGraph` derives them from `entityRef`,
`supersededBy`, and the `links` field. Give every claim from one document the
same `entityRef` and they join through one entity node — which is what makes the
document a visible cluster in the graph.

## Wiring the MCP server

The service already answers MCP at `POST /mcp`. It is not registered with any
agent yet.

```jsonc
// ~/.claude.json — mcpServers
 "memory": {
  "type": "http",
  "url": "http://127.0.0.1:8787/mcp",
  "headers": { "Authorization": "Bearer <token from ~/.memory/harness.json>" }
}
```

The token grants the namespaces it was minted for. An import can only write
where the token already reaches.

## What is missing

**Document identity.** Nothing records that a set of memories came from one
file. `entityRef` approximates it, but an entity is a subject, not a source — two
documents about the same subject collapse into one entity.

Needed: a `source` on the memory, carrying the document slug and content hash.

**Re-import.** `idempotencyKey` makes a repeat safe; it does not make a revision
correct. A claim the new version dropped stays stored forever.

Needed: import compares the stored set for a document against the new set, and
supersedes what is gone. Supersession already exists — nothing reaches it.

**Deleting a document.** No way to remove a document's memories as a set.
`memory_forget` takes one id.

**Structure.** A document's own links cannot become edges. Memory frontmatter
carries `links: [{kind, targetId}]` and `buildGraph` honours them, but
`WriteRequest` has no `links` field, so nothing can reach it.

Needed: plumb `links` through write. The edge vocabulary has no generic
`references`; the nearest is `elaborates`.

**Chunking.** The agent decides where a document splits. There is no guidance
and no helper.

## What this is not

memory stores atomic claims, not documents. Import shreds a document into
assertions and keeps the assertions. The prose does not survive, and the
document cannot be reconstructed from what is stored.

If the goal is to retrieve pages, this is the wrong store, and a document index
belongs beside it rather than inside it.

## Order of work

1. `source` on the memory, set by write. Makes a document identifiable.
2. `links` through write. Makes a document's structure visible in the graph.
3. Re-import diffing, superseding what a revision dropped.
4. Delete-by-source.

One and two are small. Three needs a decision about what a revision means when a
claim was already superseded by a conversation.
