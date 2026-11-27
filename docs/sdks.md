# SDKs

| Language   | Package             | Install                      | Guide                                           |
| ---------- | ------------------- | ---------------------------- | ----------------------------------------------- |
| Rust       | `bfm` on crates.io  | `cargo add bfm`              | [sdks/rust](../sdks/rust/README.md)             |
| TypeScript | `@superaligned/bfm` | `pnpm add ./sdks/typescript` | [sdks/typescript](../sdks/typescript/README.md) |
| Python     | `bfm`               | `pip install ./sdks/python`  | [sdks/python](../sdks/python/README.md)         |

Only the Rust SDK is published so far. Each example links two facts to the same
entity and asks a question that only the link answers. For turns, document
ingest, the graph API (`/v1/graphs/...`), point-in-time `revision` / `as_of`
reads, and `BFM-On-Behalf-Of` token delegation, see below and [api.md](api.md).

## Rust

```rust
use bfm::{Client, Recall, Write};

#[tokio::main]
async fn main() -> Result<(), bfm::Error> {
    let bfm = Client::builder("http://127.0.0.1:8787").build()?;
    for (text, cat) in [
        ("Orbit stores everything in PostgreSQL 18.", "decision"),
        ("Orbit deploys go through Coolify.", "fact"),
    ] {
        bfm.memories().write(&Write::new(text, cat).entity_ref("project:orbit")).await?;
    }
    let r = bfm.recalls().run(&Recall::new("How do we ship Orbit?")).await?;
    println!("{}", r.context);
    Ok(())
}
```

## TypeScript

```ts
import { makeBfmClient, runPromise } from "@superaligned/bfm";

const bfm = await runPromise(makeBfmClient({ baseUrl: "http://127.0.0.1:8787" }));
for (const [content, category] of [
  ["Orbit stores everything in PostgreSQL 18.", "decision"],
  ["Orbit deploys go through Coolify.", "fact"],
]) {
  await runPromise(bfm.memories.write({ content, category, entityRef: "project:orbit" }));
}
const recall = await runPromise(bfm.recalls.run({ prompt: "How do we ship Orbit?" }));
console.log(recall.context);
```

Built on [Effect](https://effect.website): `runPromise` turns a call into a
promise, or yield the calls inside `Effect.gen`.

## Python

```python
from bfm import Client

with Client("http://127.0.0.1:8787") as bfm:
    bfm.memories.write("Orbit stores everything in PostgreSQL 18.", "decision", entity_ref="project:orbit")
    bfm.memories.write("Orbit deploys go through Coolify.", "fact", entity_ref="project:orbit")
    print(bfm.recalls.run("How do we ship Orbit?").context)
```

`AsyncClient` has the same methods for asyncio.

## What a recall returns

| Field                 | Meaning                                                            |
| --------------------- | ------------------------------------------------------------------ |
| `context`             | Markdown packed under a token budget, ready to put in a prompt     |
| memories (on request) | The memories it was built from, with ids and text                  |
| `degraded`            | `true` when part of the search was unavailable, such as embeddings |

Writing content the server already holds is not an error: it returns the
existing id with `duplicate: true`.

## Graph API (`/v1/graphs/...`)

All three SDKs cover the versioned graph endpoints: graph catalog CRUD, node and edge reads/erasure, atomic `mutate` batches, vector storage and search, lexical and hybrid search, structured node `query`, JSON/TOML `ontology` export and import, named `projections`, `aliases`, `source-turns`, worker helpers (`bump_recurrence` / `bumpRecurrence`, `corrections`, `extraction` snapshot), and graph algorithms (`traverse`, `paths`, `pagerank`).

### Point-in-time views (`revision` and `as_of`)

Graph reads, search, query, projection resolution, and traversal/path/pagerank calls accept an optional integer `revision` (pinning an exact graph commit) and/or RFC 3339 `as_of` timestamp (valid-time filter).

### Delegation (`BFM-On-Behalf-Of`)

Service tokens with the `delegate` scope can pass `BFM-On-Behalf-Of` to act within the intersection of their own grants and the origin token's grants, attributing writes to the origin token:

- **Rust**: `Client::builder(url).on_behalf_of(token_id).build()?` or `client.with_on_behalf_of(token_id)?` (plus `client.without_on_behalf_of()`), paired with `client.graphs()`.
- **TypeScript**: `makeBfmClient({ baseUrl, bearer, onBehalfOf })` or per-call `{ onBehalfOf }` options on any method under `bfm.graphs.*`.
- **Python**: `Client(base_url, bearer=..., on_behalf_of=...)` (or `AsyncClient`) or per-call `on_behalf_of=` on any method under `client.graphs.*`.

### Graph examples

#### Rust (`client.graphs()`)

```rust
use bfm::{Client, CreateGraph, NodeListQuery, TraverseRequest};

let bfm = Client::builder("http://127.0.0.1:8787")
    .bearer(service_token)
    .on_behalf_of("tok-origin")
    .build()?;
let g = bfm.graphs();
let _ = g.create(&CreateGraph::new("team")).await?;
let rev1 = g.get("team").await?.revision.unwrap_or(0);
let nodes = g.list_nodes("team", &NodeListQuery::new().revision(rev1).as_of("2026-06-01T00:00:00Z")).await?;
let walked = g.traverse("team", &TraverseRequest::new(["node_1"]).max_hops(2).revision(rev1)).await?;
```

#### TypeScript (`client.graphs`)

```ts
const bfm = await runPromise(makeBfmClient({ baseUrl: "http://127.0.0.1:8787", bearer: serviceToken }));
const g = await runPromise(bfm.graphs.get("team"));
const rev = g.revision ?? 0;
const nodes = await runPromise(
  bfm.graphs.nodes.list("team", { revision: rev, as_of: "2026-06-01T00:00:00Z" }, { onBehalfOf: "tok-origin" }),
);
const walked = await runPromise(bfm.graphs.traverse("team", { seeds: ["node_1"], max_hops: 2, revision: rev }));
```

#### Python (`client.graphs`)

```python
with Client("http://127.0.0.1:8787", bearer=service_token, on_behalf_of="tok-origin") as bfm:
    rev = bfm.graphs.get("team").revision or 0
    nodes = bfm.graphs.list_nodes("team", revision=rev, as_of="2026-06-01T00:00:00Z")
    walked = bfm.graphs.traverse("team", ["node_1"], max_hops=2, revision=rev)
```
