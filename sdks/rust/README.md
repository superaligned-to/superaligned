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
    let bfm = Client::builder("http://127.0.0.1:8787").namespace("team").build()?;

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

## Errors

Every call returns `Result<T, bfm::Error>`. Match on `err.kind()`. Server codes
map to the kinds of the same name (`InvalidRequest`, `NotFound`, `RateLimited`
and so on). `Transport` and `Timeout` mean no usable answer, and
`request_sent()` says whether the request may have arrived. `Display` never
prints a body, a token or a prompt.

A server behind sign-in needs a token: `ClientBuilder::bearer`. Calls time out
after 30 seconds (`ClientBuilder::timeout`).

## Scope

Covers health, namespaces, memories, recalls, turns, ingest and the graph, as
described in `contracts/openapi.json`. Admin and settings routes are not here.
The API may change in minor releases before 1.0. MIT licensed.
