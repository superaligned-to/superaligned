# superaligned

Rust client for the HTTP API of a Superaligned server. Async on your Tokio runtime and
one request per call: no retries, no background tasks, no hidden state.

```sh
cargo add superaligned
cargo add tokio --features macros,rt-multi-thread
cargo add serde_json
```

Start a server with `superaligned serve` (or the Docker image), then pick the path that
fits how your data arrives.

## Write facts and link them

`entity_ref` ties a memory to an entity node, and every memory about
`project:orbit` lands on the same node. Recall walks those links, so a question
about Orbit finds facts that never mention the word.

```rust,no_run
use superaligned::{ApplyBatch, BatchOp, BatchWrite, Client, Recall};

#[tokio::main]
async fn main() -> Result<(), superaligned::Error> {
    let client = Client::builder("http://127.0.0.1:8787").build()?;

    let ops = [
        ("Orbit stores everything in PostgreSQL 18.", "decision"),
        ("Orbit's deploys go through Coolify.", "fact"),
    ]
    .map(|(text, cat)| BatchOp::write(BatchWrite::new(text, cat).entity_ref("project:orbit")));
    client.graphs().apply("default", &ApplyBatch::new(ops)).await?;

    let r = client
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
use superaligned::{ApplyBatch, BatchOp, BatchWrite, Client, Link, LinkKind, Source};

async fn cite(client: &Client, earlier: &str) -> Result<(), superaligned::Error> {
    let w = BatchWrite::new("Orbit moved to PostgreSQL 18 for JSON indexing.", "decision")
        .source(Source::new().kind("slack").url("https://chat.example/p1").quote("go with 18"))
        .link(Link::new(LinkKind::Corrects, earlier))
        .link(Link::relation("rests_on", earlier).weight(0.5));
    let res = client
        .graphs()
        .apply("default", &ApplyBatch::new([BatchOp::write(w)]))
        .await?;
    println!("{:?}", res.results);
    Ok(())
}
```

## Errors

Every call returns `Result<T, superaligned::Error>`. Match on `err.kind()`. Server codes
map to the kinds of the same name (`InvalidRequest`, `NotFound`, `RateLimited`
and so on). `Transport` and `Timeout` mean no usable answer, and
`request_sent()` says whether the request may have arrived. `Display` never
prints a body, a token or a prompt.

`ClientBuilder::bearer` sends a bearer token when the server requires authentication
(`auth_mode = "tokens"`); a local server on loopback with `auth_mode = "none"` needs none.
Calls time out after 30 seconds (`ClientBuilder::timeout`).

## ACLP

Enable the optional `aclp` feature (`cargo add superaligned --features aclp`) for the `superaligned::aclp` module, which provides `ContextItem`, `ContextReply`, `context_result_schema`, `RecallConfig`, `recall_for_input`, and `recall_callbacks` for wiring `Client` directly into `aclp::Server`.

## Scope

Covers health, recalls, and the versioned graph API (`/v1/graphs/...`,
via `client.graphs()`, including `revision`/`as_of` reads and
`BFM-On-Behalf-Of` delegation via `ClientBuilder::on_behalf_of` and
`Client::with_on_behalf_of`), as described in `contracts/openapi.json`.
The API may change in minor releases before 1.0. MIT licensed.
