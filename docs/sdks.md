# SDKs

| Language   | Package             | Install                      | Guide                                           |
| ---------- | ------------------- | ---------------------------- | ----------------------------------------------- |
| Rust       | `bfm` on crates.io  | `cargo add bfm`              | [sdks/rust](../sdks/rust/README.md)             |
| TypeScript | `@superaligned/bfm` | `pnpm add ./sdks/typescript` | [sdks/typescript](../sdks/typescript/README.md) |
| Python     | `bfm`               | `pip install ./sdks/python`  | [sdks/python](../sdks/python/README.md)         |

Only the Rust SDK is published so far. All three SDKs talk to the versioned graph HTTP API (`/v1/graphs/...`), plus `health`, `recalls`, `turns`, and `ingest`. For the complete HTTP surface (including derived community runs under `/v1/graphs/{graph}/communities/...`), see [api.md](api.md) and [openapi.json](openapi.json).

For Rust applications that want to embed the graph engine in-process without running an HTTP server, depend on the workspace crates `bfm-service` and `bfm-store` directly.

## What the graph SDKs cover

- **Graph catalog**: `list`, `create` (with ontology binding), `get`, `delete`.
- **Nodes and edges**: `list_nodes` / `nodes.list`, `get_node` / `nodes.get`, `erase_node` / `nodes.erase` (`DELETE /v1/graphs/{graph}/nodes/{id}`), `list_edges` / `edges.list`, `get_edge` / `edges.get`.
- **Atomic mutation batches**: `mutate` (`POST /v1/graphs/{graph}/mutate`) with `write`, `add_node`, `set_node`, `close_node`, `add_edge`, `set_edge`, `close_edge`, `retract`, `add_links`, and `update_attributes`.
- **Vectors & search**: `put_vector` / `nodes.putVector`, `search_vectors` / `vectors.search`, `search_lexical` / `search.lexical`, `search_hybrid` / `search.hybrid`, and structured `query`.
- **Ontologies**: JSON and TOML `export` / `import` (`/v1/graphs/{graph}/ontology`, `/v1/graphs/{graph}/ontology/import`).
- **Projections**: `list`, `put`, `get`, `delete`, `versions`, `resolve`.
- **Graph algorithms**: `traverse`, `paths`, `pagerank`.
- **Worker helpers**: `aliases`, `source_turns` / `sourceTurns`, `bump_recurrence` / `bumpRecurrence`, `corrections`, and `extraction` snapshot.
- **Prompt-ready recall & ingestion**: `recalls` (`run`, `list`, `feedback`), `turns` (`send`), `ingest` (`send` / `send_batch`), and `health`.

Derived community detection endpoints (`/v1/graphs/{graph}/communities/...`) are served over HTTP; dedicated SDK wrapper methods are not added yet.

## Rust

```rust
use bfm::{
    BatchOp, BatchWrite, Client, CreateGraph, GraphTraverse, LexicalSearch, MutateBatch,
    NodeListQuery, Recall,
};

#[tokio::main]
async fn main() -> Result<(), bfm::Error> {
    let bfm = Client::builder("http://127.0.0.1:8787").build()?;
    let g = bfm.graphs();

    let _ = g.create(&CreateGraph::new("orbit")).await?;
    let batch = MutateBatch::new([
        BatchOp::write(
            BatchWrite::new("Orbit stores everything in PostgreSQL 18.", "decision")
                .entity_ref("project:orbit"),
        ),
        BatchOp::write(
            BatchWrite::new("Orbit deploys go through Coolify.", "fact")
                .entity_ref("project:orbit"),
        ),
    ])
    .idempotency_key("orbit-seed-1");

    let committed = g.mutate("orbit", &batch).await?;
    let rev = committed.revision;

    let hits = g.search_lexical("orbit", &LexicalSearch::new("Orbit Coolify")).await?;
    let nodes = g
        .list_nodes("orbit", &NodeListQuery::new().revision(rev).as_of("2026-06-01T00:00:00Z"))
        .await?;
    if let Some(first) = nodes.nodes.first() {
        let _walked = g
            .traverse("orbit", &GraphTraverse::new([first.id.as_str()]).max_hops(2).revision(rev))
            .await?;
    }
    println!("{} lexical hits at revision {rev}", hits.hits.len());

    let recall = bfm.recalls().run(&Recall::new("How do we ship Orbit?")).await?;
    println!("{}", recall.context);
    Ok(())
}
```

## TypeScript

Built on [Effect](https://effect.website): `runPromise` turns a call into a promise, or yield calls inside `Effect.gen`.

```ts
import { makeBfmClient, runPromise } from "@superaligned/bfm";

const bfm = await runPromise(makeBfmClient({ baseUrl: "http://127.0.0.1:8787" }));

await runPromise(bfm.graphs.create({ name: "orbit", ontology: "default" }));
const committed = await runPromise(
  bfm.graphs.mutate("orbit", {
    idempotency_key: "orbit-seed-1",
    operations: [
      {
        op: "write",
        content: "Orbit stores everything in PostgreSQL 18.",
        category: "decision",
        entity_ref: "project:orbit",
      },
      {
        op: "write",
        content: "Orbit deploys go through Coolify.",
        category: "fact",
        entity_ref: "project:orbit",
      },
    ],
  }),
);

const rev = committed.revision;
const hits = await runPromise(bfm.graphs.search.lexical("orbit", { text: "Orbit Coolify" }));
const nodes = await runPromise(
  bfm.graphs.nodes.list("orbit", { revision: rev, as_of: "2026-06-01T00:00:00Z" }),
);
if (nodes.nodes[0]) {
  await runPromise(
    bfm.graphs.traverse("orbit", { seeds: [nodes.nodes[0].id], max_hops: 2, revision: rev }),
  );
}
console.log(`${hits.hits.length} lexical hits at revision ${rev}`);

const recall = await runPromise(bfm.recalls.run({ prompt: "How do we ship Orbit?" }));
console.log(recall.context);
```

## Python

`Client` is synchronous; `AsyncClient` exposes the same methods for `asyncio`.

```python
from bfm import Client

with Client("http://127.0.0.1:8787") as bfm:
    bfm.graphs.create("orbit", ontology="default")
    committed = bfm.graphs.mutate(
        "orbit",
        [
            {
                "op": "write",
                "content": "Orbit stores everything in PostgreSQL 18.",
                "category": "decision",
                "entity_ref": "project:orbit",
            },
            {
                "op": "write",
                "content": "Orbit deploys go through Coolify.",
                "category": "fact",
                "entity_ref": "project:orbit",
            },
        ],
        idempotency_key="orbit-seed-1",
    )
    rev = committed.revision
    hits = bfm.graphs.search_lexical("orbit", "Orbit Coolify")
    nodes = bfm.graphs.list_nodes("orbit", revision=rev, as_of="2026-06-01T00:00:00Z")
    if nodes.nodes:
        bfm.graphs.traverse("orbit", [nodes.nodes[0].id], max_hops=2, revision=rev)
    print(f"{len(hits.hits)} lexical hits at revision {rev}")
    print(bfm.recalls.run("How do we ship Orbit?").context)
```

## Point-in-time views (`revision` and `as_of`)

Graph reads, lexical/vector/hybrid search, structured `query`, projection `resolve`, and `traverse`/`paths`/`pagerank` calls accept an optional integer `revision` (pinning an exact graph commit) and/or RFC 3339 `as_of` timestamp (valid-time filter).

## Delegation (`BFM-On-Behalf-Of`)

Service tokens with `delegate = true` can pass `BFM-On-Behalf-Of` to act within the intersection of their own grants and the origin token's grants, attributing writes to the origin token:

- **Rust**: `Client::builder(url).bearer(service_token).on_behalf_of("tok-origin").build()?` or `client.with_on_behalf_of("tok-origin")?` (plus `client.without_on_behalf_of()`).
- **TypeScript**: `makeBfmClient({ baseUrl, bearer: serviceToken, onBehalfOf: "tok-origin" })` or per-call `{ onBehalfOf: "tok-origin" }` options on any method under `bfm.graphs.*`.
- **Python**: `Client(base_url, bearer=service_token, on_behalf_of="tok-origin")` (or `AsyncClient`) or per-call `on_behalf_of="tok-origin"` on any method under `client.graphs.*`.

## What a recall returns

| Field                 | Meaning                                                            |
| --------------------- | ------------------------------------------------------------------ |
| `context`             | Markdown packed under a token budget, ready to put in a prompt     |
| memories (on request) | The records it was built from, with IDs and text                   |
| `degraded`            | `true` when part of the search was unavailable, such as embeddings |
