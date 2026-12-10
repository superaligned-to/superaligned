# SDKs

| Language   | Package             | Install                      | Guide                                           |
| ---------- | ------------------- | ---------------------------- | ----------------------------------------------- |
| Rust       | `superaligned`      | `cargo add superaligned`     | [sdks/rust](../sdks/rust/README.md)             |
| TypeScript | `@superaligned/sdk` | `pnpm add @superaligned/sdk` | [sdks/typescript](../sdks/typescript/README.md) |
| Python     | `superaligned`      | `pip install superaligned`   | [sdks/python](../sdks/python/README.md)         |

All three SDKs expose the same elemental memory and graph verbs as the Superaligned CLI and MCP server (`remember`, `recall`, `search`, `get`, `list`, `update`, `correct`, `retract`, `forget`, `link`, `neighbors`, `create_entity`/`createEntity`, `close_entity`/`closeEntity`, `batch`), plus `graphs.*` for graph catalog and ontology management. For the complete HTTP surface, see [api.md](api.md) and [openapi.json](openapi.json).

For Rust applications that want to embed the graph engine in-process without running an HTTP server, depend on the workspace crate `bfm-engine` directly.

## What the SDKs cover

- **Elemental memory verbs**: `remember`, `recall`, `search`, `get` / `get_edge`, `list` / `list_edges`, `update`, `correct`, `retract`, `forget`, `link`, `neighbors`, `create_entity` / `close_entity`, `batch`, and `health`.
- **Graph scoping**: configure a default graph on the client (defaults to `"default"`), scope a lightweight handle via `with_graph("work")` / `client.graph("work")`, or override `graph` per call.
- **Graph catalog & ontologies**: `graphs.list`, `create`, `get`, `delete`, `stats`, `gc`, and ontology `export` / `bind` / `import`.
- **ACLP integration**: optional [ACLP](https://github.com/superaligned-to/aclp) lifecycle helpers (`superaligned::aclp`, `@superaligned/sdk/aclp`, `superaligned.aclp`) to pair with [aclp-sdk](https://github.com/superaligned-to/aclp-sdk).

## TypeScript

Use `createClient` for direct `async`/`await` calls, or `makeSuperalignedClient` when composing inside [Effect](https://effect.website) pipelines:

```ts
import { createClient } from "@superaligned/sdk";

const client = createClient({
  baseUrl: "http://127.0.0.1:8787",
  bearer: process.env.SUPERALIGNED_TOKEN,
});

await client.graphs.create({ name: "backend", ontology: "default" });
const scoped = client.graph("backend");

const committed = await scoped.remember({
  content: "Use PostgreSQL 18 for primary application storage.",
  type: "decision",
  about: "service:api",
  idempotencyKey: "storage-decision-1",
});
await scoped.remember({
  content: "Deploy services with zero-downtime rolling updates.",
  type: "procedure",
  about: "service:api",
});

const hits = await scoped.search("rolling updates");
const nodes = await scoped.list({ about: "service:api", revision: committed.revision });
if (nodes.nodes[0]) {
  await scoped.neighbors({ seeds: [nodes.nodes[0].id], max_hops: 2 });
}
console.log(`${hits.hits.length} lexical hits at revision ${committed.revision}`);

const result = await scoped.recall({ prompt: "How do we deploy services?", withMemories: true });
console.log(result.context);
```

## Python

`Client` is synchronous; `AsyncClient` exposes the exact same methods for `asyncio`.

```python
from superaligned import Client

with Client("http://127.0.0.1:8787") as client:
    client.graphs.create("backend", ontology="default")
    scoped = client.with_graph("backend")

    committed = scoped.remember(
        "Use PostgreSQL 18 for primary application storage.",
        type="decision",
        about="service:api",
        idempotency_key="storage-decision-1",
    )
    scoped.remember(
        "Deploy services with zero-downtime rolling updates.",
        type="procedure",
        about="service:api",
    )

    hits = scoped.search("rolling updates")
    nodes = scoped.list(about="service:api", revision=committed.revision)
    if nodes.nodes:
        scoped.neighbors(nodes.nodes[0].id, max_hops=2)
    print(f"{len(hits.hits)} lexical hits at revision {committed.revision}")

    result = scoped.recall("How do we deploy services?", with_memories=True)
    print(result.context)
```

## Rust

```rust
use superaligned::{Client, CreateGraph, GraphTraverse, NodeQuery, Recall, Remember};

#[tokio::main]
async fn main() -> Result<(), superaligned::Error> {
    let client = Client::new("http://127.0.0.1:8787")?;
    let _ = client.graphs().create(&CreateGraph::new("backend")).await?;
    let scoped = client.with_graph("backend");

    let committed = scoped
        .remember(
            Remember::new("Use PostgreSQL 18 for primary application storage.")
                .kind("decision")
                .about("service:api")
                .idempotency_key("storage-decision-1"),
        )
        .await?;
    scoped
        .remember(
            Remember::new("Deploy services with zero-downtime rolling updates.")
                .kind("procedure")
                .about("service:api"),
        )
        .await?;

    let hits = scoped.search("rolling updates").await?;
    let nodes = scoped
        .list(&NodeQuery::new().about("service:api").revision(committed.revision as u64))
        .await?;
    if let Some(first) = nodes.nodes.first() {
        let _walked = scoped
            .neighbors(GraphTraverse::new([first.id.as_str()]).max_hops(2))
            .await?;
    }
    println!("{} lexical hits at revision {}", hits.hits.len(), committed.revision);

    let result = scoped
        .recall(Recall::new("How do we deploy services?").with_memories(true))
        .await?;
    println!("{}", result.context);
    Ok(())
}
```

## Point-in-time views (`revision` and `as_of`)

Graph reads, `search`, `list`, and `neighbors` accept an optional integer `revision` (pinning an exact graph commit) and/or RFC 3339 `as_of` timestamp (valid-time filter).

## Delegation (`BFM-On-Behalf-Of`)

Service tokens with `delegate = true` can pass `BFM-On-Behalf-Of` to act within the intersection of their own grants and the origin token's grants, attributing writes to the origin token:

- **Rust**: `Client::builder(url).bearer(service_token).on_behalf_of("tok-origin").build()?` or `client.with_on_behalf_of("tok-origin")?` (plus `client.without_on_behalf_of()`).
- **TypeScript**: `createClient({ baseUrl, bearer: serviceToken, onBehalfOf: 'tok-origin' })` (or `makeSuperalignedClient`), or per-call `{ onBehalfOf: 'tok-origin' }`.
- **Python**: `Client(base_url, bearer=service_token, on_behalf_of="tok-origin")` (or `AsyncClient`), or per-call `on_behalf_of="tok-origin"`.

## What a recall returns

| Field                 | Meaning                                                        |
| --------------------- | -------------------------------------------------------------- |
| `context`             | Markdown packed under a token budget, ready to put in a prompt |
| memories (on request) | The records it was built from, with IDs and text               |
