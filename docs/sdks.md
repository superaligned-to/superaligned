# SDKs

| Language   | Package             | Install                      | Guide                                           |
| ---------- | ------------------- | ---------------------------- | ----------------------------------------------- |
| Rust       | `superaligned`      | `cargo add superaligned`     | [sdks/rust](../sdks/rust/README.md)             |
| TypeScript | `@superaligned/sdk` | `pnpm add @superaligned/sdk` | [sdks/typescript](../sdks/typescript/README.md) |
| Python     | `superaligned`      | `pip install ./sdks/python`  | [sdks/python](../sdks/python/README.md)         |

The Rust (`superaligned`) and TypeScript (`@superaligned/sdk`) SDKs are published on crates.io and npm; the Python package is installed from a repository checkout until PyPI publishing is enabled. All three SDKs talk to the versioned graph HTTP API (`/v1/graphs/...`), plus `health` and `recalls`. For the complete HTTP surface, see [api.md](api.md) and [openapi.json](openapi.json).

For Rust applications that want to embed the graph engine in-process without running an HTTP server, depend on the workspace crate `bfm-engine` directly.

## What the graph SDKs cover

- **Graph catalog**: `list`, `create` (with ontology binding), `get`, `delete`, `stats`, `gc`.
- **Nodes and edges**: `list_nodes` / `nodes.list`, `get_node` / `nodes.get`, `erase_node` / `nodes.erase` (`DELETE /v1/graphs/{graph}/nodes/{id}`), `list_edges` / `edges.list`, `get_edge` / `edges.get`.
- **Atomic apply batches**: `apply` (`POST /v1/graphs/{graph}/apply`) with `write`, `add_node`, `set_node`, `close_node`, `add_edge`, `set_edge`, `close_edge`, `retract`, `add_links`, and `update_attributes`.
- **Search & queries**: `search_lexical` / `search.lexical` and structured `query`.
- **Ontologies**: JSON `export` / `import` (`/v1/graphs/{graph}/ontology`, `/v1/graphs/{graph}/ontology/import`).
- **Traversal**: `traverse`.
- **Prompt-ready recall**: `recalls.run` (`POST /v1/recalls`), `graphs.recall` (`POST /v1/graphs/{graph}/recalls`), and `health`.

## Rust

```rust
use superaligned::{
    ApplyBatch, BatchOp, BatchWrite, Client, CreateGraph, GraphTraverse, LexicalSearch,
    NodeListQuery, Recall,
};

#[tokio::main]
async fn main() -> Result<(), superaligned::Error> {
    let client = Client::builder("http://127.0.0.1:8787").build()?;
    let g = client.graphs();

    let _ = g.create(&CreateGraph::new("orbit")).await?;
    let batch = ApplyBatch::new([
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

    let committed = g.apply("orbit", &batch).await?;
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

    let recall = client.recalls().run(&Recall::new("How do we ship Orbit?")).await?;
    println!("{}", recall.context);
    Ok(())
}
```

## TypeScript

Built on [Effect](https://effect.website): `runPromise` turns a call into a promise, or yield calls inside `Effect.gen`.

```ts
import { makeSuperalignedClient, runPromise } from "@superaligned/sdk";

const client = await runPromise(makeSuperalignedClient({ baseUrl: "http://127.0.0.1:8787" }));

await runPromise(client.graphs.create({ name: "orbit", ontology: "default" }));
const committed = await runPromise(
  client.graphs.apply("orbit", {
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
const hits = await runPromise(client.graphs.search.lexical("orbit", { text: "Orbit Coolify" }));
const nodes = await runPromise(client.graphs.nodes.list("orbit", { revision: rev, as_of: "2026-06-01T00:00:00Z" }));
if (nodes.nodes[0]) {
  await runPromise(client.graphs.traverse("orbit", { seeds: [nodes.nodes[0].id], max_hops: 2, revision: rev }));
}
console.log(`${hits.hits.length} lexical hits at revision ${rev}`);

const recall = await runPromise(client.recalls.run({ prompt: "How do we ship Orbit?" }));
console.log(recall.context);
```

## Python

`Client` is synchronous; `AsyncClient` exposes the same methods for `asyncio`.

```python
from superaligned import Client

with Client("http://127.0.0.1:8787") as client:
    client.graphs.create("orbit", ontology="default")
    committed = client.graphs.apply(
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
    hits = client.graphs.search_lexical("orbit", "Orbit Coolify")
    nodes = client.graphs.list_nodes("orbit", revision=rev, as_of="2026-06-01T00:00:00Z")
    if nodes.nodes:
        client.graphs.traverse("orbit", [nodes.nodes[0].id], max_hops=2, revision=rev)
    print(f"{len(hits.hits)} lexical hits at revision {rev}")
    print(client.recalls.run("How do we ship Orbit?").context)
```

## Point-in-time views (`revision` and `as_of`)

Graph reads, lexical search, structured `query`, and `traverse` calls accept an optional integer `revision` (pinning an exact graph commit) and/or RFC 3339 `as_of` timestamp (valid-time filter).

## Delegation (`BFM-On-Behalf-Of`)

Service tokens with `delegate = true` can pass `BFM-On-Behalf-Of` to act within the intersection of their own grants and the origin token's grants, attributing writes to the origin token:

- **Rust**: `Client::builder(url).bearer(service_token).on_behalf_of("tok-origin").build()?` or `client.with_on_behalf_of("tok-origin")?` (plus `client.without_on_behalf_of()`).
- **TypeScript**: `makeSuperalignedClient({ baseUrl, bearer: serviceToken, onBehalfOf: "tok-origin" })` or per-call `{ onBehalfOf: "tok-origin" }` options on any method under `client.graphs.*`.
- **Python**: `Client(base_url, bearer=service_token, on_behalf_of="tok-origin")` (or `AsyncClient`) or per-call `on_behalf_of="tok-origin"` on any method under `client.graphs.*`.

## What a recall returns

| Field                 | Meaning                                                        |
| --------------------- | -------------------------------------------------------------- |
| `context`             | Markdown packed under a token budget, ready to put in a prompt |
| memories (on request) | The records it was built from, with IDs and text               |
