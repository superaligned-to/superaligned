# bfm

Rust client for the HTTP API of a BFM server. Async on your Tokio runtime and
one request per call: no retries, no background tasks, no hidden state.

```sh
cargo add bfm
cargo add tokio --features macros,rt-multi-thread
cargo add serde_json
```

Start a server with `bfm serve` (or the Docker image), then pick the path that
fits how your data arrives.

## Write facts and link them

`entity_ref` ties a memory to an entity node, and every memory about
`project:orbit` lands on the same node. Recall walks those links, so a question
about Orbit finds facts that never mention the word.

```rust,no_run
use bfm::{Client, Recall, Write};

#[tokio::main]
async fn main() -> Result<(), bfm::Error> {
    let bfm = Client::builder("http://127.0.0.1:8787").build()?;

    for (text, cat) in [
        ("Orbit stores everything in PostgreSQL 18.", "decision"),
        ("Orbit's deploys go through Coolify.", "fact"),
    ] {
        bfm.memories()
            .write(
                &Write::new(text, cat)
                    .entity_ref("project:orbit")
                    .attribute("owner", "platform"),
            )
            .await?;
    }

    let r = bfm
        .recalls()
        .run(&Recall::new("How do we ship Orbit?").max_hops(2).with_memories(true))
        .await?;
    println!("{}", r.context);
    Ok(())
}
```

Writing the same content twice returns the existing id with `duplicate: true`.

A write can say where the claim came from and how it relates to stored
memories. `update` then changes a memory's attributes in place, and `link`
adds links to a stored memory, so a link back can close a cycle.

```rust,no_run
use bfm::{AttributesPatch, Client, Link, LinkKind, Source, Write};

async fn cite(bfm: &Client, earlier: &str) -> Result<(), bfm::Error> {
    let w = bfm
        .memories()
        .write(
            &Write::new("Orbit moved to PostgreSQL 18 for JSON indexing.", "decision")
                .source(Source::new().kind("slack").url("https://chat.example/p1").quote("go with 18"))
                .link(Link::new(LinkKind::Corrects, earlier))
                .link(Link::relation("rests_on", earlier).weight(0.5)),
        )
        .await?;
    if let Some(id) = w.id {
        let patch = AttributesPatch::new().set("owner", "platform").remove("draft");
        let file = bfm.memories().update(&id, &patch).await?;
        println!("{:?}", file.frontmatter.structured_attributes);
        let back = [Link::new(LinkKind::Elaborates, &id)];
        bfm.memories().link(earlier, &back).await?;
    }
    Ok(())
}
```

`get` also returns a replaced memory, with the status `superseded` and
`superseded_by` naming its successor.

## Ingest raw material

Don't write memories by hand when you have the source. Send conversation turns
or documents and the server extracts memories, entities and relations itself,
using the extraction model it is configured with.

```rust,no_run
use bfm::{Client, Item, Kind, Role, Turn};
use serde_json::json;

async fn feed(bfm: &Client) -> Result<(), bfm::Error> {
    bfm.turns()
        .send(&Turn::new("chat-42", Role::User, "We're moving Orbit off Redis, it keeps OOMing.").flush())
        .await?;

    let doc = Item::new(
        "wiki",
        Kind::Document,
        json!({"title": "Orbit runbook", "text": "Orbit is owned by the platform team. Rollbacks use the previous image tag."}),
    )
    .external_id("wiki:orbit-runbook");
    let res = bfm.ingest().send_batch(&[doc]).await?;
    println!("queued {}, duplicates {}", res.accepted, res.duplicate);
    Ok(())
}
```

`turns().send` waits and tells you how many memories it extracted.
`ingest()` queues work and returns at once. Use an `external_id` so a retry is
a duplicate, not a second copy. A full queue answers `RateLimited` with
`retry_after`.

## Read the graph

The graph is what recall walks: memory nodes, entity nodes (`entity:<ref>`),
and the edges between them. Pass an instant to see what was believed then.

```rust,no_run
use bfm::Client;

async fn orbit(bfm: &Client) -> Result<(), bfm::Error> {
    let g = bfm.graph(None).await?;
    let about: Vec<_> = g
        .edges
        .iter()
        .filter(|e| e.to == "entity:project:orbit")
        .filter_map(|e| g.nodes.iter().find(|n| n.id == e.from))
        .filter_map(|n| n.content.as_deref())
        .collect();
    println!("{} memories about Orbit: {about:#?}", about.len());

    let then = bfm.graph(Some("2026-01-01T00:00:00Z")).await?;
    println!("graph {} had {} nodes", then.version, then.nodes.len());
    Ok(())
}
```

`graph_with_attributes` reads the same graph with each memory node's
`structured_attributes`. A `relation` edge carries its `label`, and an edge
built from a written link carries the weight its writer gave it.

## Errors

Every call returns `Result<T, bfm::Error>`. Match on `err.kind()`. Server codes
map to the kinds of the same name (`InvalidRequest`, `NotFound`, `RateLimited`
and so on). `Transport` and `Timeout` mean no usable answer, and
`request_sent()` says whether the request may have arrived. `Display` never
prints a body, a token or a prompt.

`ClientBuilder::bearer` sends a bearer token; the server does not check one
yet. Calls time out after 30 seconds (`ClientBuilder::timeout`).

## Scope

Covers health, memories, recalls, turns, ingest, the graph (`/v1/graph`), and
the versioned graph API (`/v1/graphs/...`, via `client.graphs()`, including
`revision`/`as_of` reads and `BFM-On-Behalf-Of` delegation via
`ClientBuilder::on_behalf_of` and `Client::with_on_behalf_of`), as
described in `contracts/openapi.json`. Admin and settings routes are not here.
The API may change in minor releases before 1.0. MIT licensed.
