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
use bfm::{BatchOp, BatchWrite, Client, MutateBatch, Recall};

#[tokio::main]
async fn main() -> Result<(), bfm::Error> {
    let bfm = Client::builder("http://127.0.0.1:8787").build()?;

    let ops = [
        ("Orbit stores everything in PostgreSQL 18.", "decision"),
        ("Orbit's deploys go through Coolify.", "fact"),
    ]
    .map(|(text, cat)| BatchOp::write(BatchWrite::new(text, cat).entity_ref("project:orbit")));
    bfm.graphs().mutate("default", &MutateBatch::new(ops)).await?;

    let r = bfm
        .recalls()
        .run(&Recall::new("How do we ship Orbit?").max_hops(2).with_memories(true))
        .await?;
    println!("{}", r.context);
    Ok(())
}
```

A batch is atomic. Writing the same content twice answers `Deduplicated` with
the id it kept.

A write can say where the claim came from and how it relates to stored
memories. `BatchOp::add_links` adds links to a stored memory and
`BatchOp::update_attributes` patches its attributes, in the same batch.

```rust,no_run
use bfm::{BatchOp, BatchWrite, Client, Link, LinkKind, MutateBatch, Source};

async fn cite(bfm: &Client, earlier: &str) -> Result<(), bfm::Error> {
    let w = BatchWrite::new("Orbit moved to PostgreSQL 18 for JSON indexing.", "decision")
        .source(Source::new().kind("slack").url("https://chat.example/p1").quote("go with 18"))
        .link(Link::new(LinkKind::Corrects, earlier))
        .link(Link::relation("rests_on", earlier).weight(0.5));
    let res = bfm
        .graphs()
        .mutate("default", &MutateBatch::new([BatchOp::write(w)]))
        .await?;
    println!("{:?}", res.results);
    Ok(())
}
```

## Errors

Every call returns `Result<T, bfm::Error>`. Match on `err.kind()`. Server codes
map to the kinds of the same name (`InvalidRequest`, `NotFound`, `RateLimited`
and so on). `Transport` and `Timeout` mean no usable answer, and
`request_sent()` says whether the request may have arrived. `Display` never
prints a body, a token or a prompt.

`ClientBuilder::bearer` sends a bearer token; the server does not check one
yet. Calls time out after 30 seconds (`ClientBuilder::timeout`).

## Scope

Covers health, recalls, and the versioned graph API (`/v1/graphs/...`,
via `client.graphs()`, including projections, community runs,
`revision`/`as_of` reads and `BFM-On-Behalf-Of` delegation via
`ClientBuilder::on_behalf_of` and `Client::with_on_behalf_of`), as
described in `contracts/openapi.json`.
The API may change in minor releases before 1.0. MIT licensed.
