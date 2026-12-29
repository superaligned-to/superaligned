# superaligned

Rust client for the [Superaligned](https://github.com/superaligned-to/superaligned) HTTP API. Async on your Tokio runtime and one request per call: no retries, no background tasks, no hidden state.

```sh
cargo add superaligned
cargo add tokio --features macros,rt-multi-thread
```

Start a local server with `superaligned start --here`, or point at Personal Cloud (`https://platform.superaligned.to`) with a bearer API key.

## Quickstart

Store durable memories with `remember`, retrieve token-budgeted context with `recall`, and follow links across your knowledge graph:

```rust,no_run
use superaligned::{Client, Recall, Remember};

#[tokio::main]
async fn main() -> Result<(), superaligned::Error> {
    let client = Client::new("http://127.0.0.1:8787")?;

    client
        .remember(
            Remember::new("Use PostgreSQL 18 for primary application storage.")
                .kind("decision")
                .workspace("backend"),
        )
        .await?;

    let result = client
        .recall(Recall::new("Which database do we use?").with_memories(true))
        .await?;
    println!("{}", result.context);
    Ok(())
}
```

Simple calls accept plain strings directly:

```rust,no_run
use superaligned::Client;

async fn example(client: &Client) -> Result<(), superaligned::Error> {
    client.remember("Deploy services with zero-downtime rolling updates.").await?;
    let recalled = client.recall("How do we deploy services?").await?;
    let hits = client.search("rolling updates").await?;
    println!("{} ({} lexical hits)", recalled.context, hits.hits.len());
    Ok(())
}
```

## Elemental API

Every core verb lives directly on `Client` (matching Superaligned's CLI and MCP surface) and defaults to the `"default"` graph. Use `Client::builder(url).graph("work").build()?` or `client.with_graph("work")` to scope to another graph:

| Method | Purpose |
| --- | --- |
| `client.remember(req)` | Store a durable memory (`Remember::new(...)` or `&str`) |
| `client.recall(req)` | Retrieve token-budgeted context (`Recall::new(...)` or `&str`) |
| `client.search(req)` | Lexical BM25 search (`LexicalSearch::new(...)` or `&str`) |
| `client.get(id)` / `get_at(id, &view)` | Read a node by id (optional `revision` / `as_of`) |
| `client.list(&query)` | Filter and list nodes (`NodeQuery::new().workspace(...)`) |
| `client.update(id, &patch)` | Update attributes, links, or lifecycle state |
| `client.correct(id, req)` | Atomically write a replacement memory and supersede the old one |
| `client.retract(id)` / `retract_with(id, &opts)` | Soft-retract an outdated memory while preserving history |
| `client.forget(id)` | Permanently erase a node and its edges |
| `client.link(from, edge_type, to)` | Add a typed directed relationship edge |
| `client.neighbors(req)` | Traverse a bounded k-hop neighborhood (`GraphTraverse` or seed `&str`) |
| `client.create_entity(kind, name)` / `close_entity(id)` | Create or close canonical entity nodes |
| `client.batch(&batch)` | Apply an atomic multi-operation batch |
| `client.graphs()` | Manage named graphs (`list`, `create`, `get`, `delete`, `stats`, `gc`, schemas) |

Correcting an outdated memory atomically writes the replacement, links it with a `corrects` edge, and retracts the prior record:

```rust,no_run
use superaligned::{Client, Correct};

async fn supersede(client: &Client, old_id: &str) -> Result<(), superaligned::Error> {
    let res = client
        .correct(
            old_id,
            Correct::new("Store session tokens in PostgreSQL instead of Redis.")
                .reason("removed Redis dependency"),
        )
        .await?;
    println!("committed revision {}", res.revision);
    Ok(())
}
```

## Errors

Every call returns `Result<T, superaligned::Error>`. Match on `err.kind()`. Server codes map to the kinds of the same name (`InvalidRequest`, `NotFound`, `RateLimited`, and so on). `Transport` and `Timeout` mean no usable answer, and `request_sent()` says whether the request may have arrived. `Display` never prints a body, a token, or a prompt.

Use `Client::builder(url).bearer(token).build()?` when authenticating against Personal Cloud or a token-protected server (`auth_mode = "tokens"`). For tokens that refresh, pass a `TokenSource` to `ClientBuilder::token_source`: the client asks it for the token on every call and, after a 401, asks once more with the refused token. Calls time out after 30 seconds (`ClientBuilder::timeout`).

## ACLP

Enable the optional `aclp` feature (`cargo add superaligned --features aclp`) for `superaligned::aclp`, which wires `Client` directly into [ACLP](https://github.com/superaligned-to/aclp) (`aclp::Server`) lifecycle callbacks (`ContextItem`, `ContextReply`, `context_result_schema`, `RecallConfig`, `recall_for_input`, and `recall_callbacks`).

## Scope

Covers health, recalls, elemental memory verbs, and the versioned graph HTTP API (`/v1/graphs/...`, including `revision`/`as_of` reads and `Superaligned-On-Behalf-Of` delegation via `ClientBuilder::on_behalf_of` and `Client::with_on_behalf_of`), verified against `contracts/openapi.json`. The API may change in minor releases before 1.0. MIT licensed.
