# bfm

Rust client for the HTTP API of a BFM (Blazingly Fast Memory) server. Use it from a service or an agent to store memories, recall the context for a prompt and hand items to the server's ingest queue.

It is async on your Tokio runtime and makes one HTTP request per call. It does not retry, follow redirects or run background tasks. It depends on no other BFM crate.

## Install

`bfm` is not on crates.io yet. Until it is, depend on a checkout of the BFM repository:

```toml
[dependencies]
bfm = { path = "../bfm/sdks/rust" }
tokio = { version = "1", features = ["macros", "rt-multi-thread"] }
```

## Quickstart

Start a local server with `bfm serve`, then write a memory and recall it for a prompt:

```rust,no_run
use bfm::{Client, Recall, Write};

#[tokio::main]
async fn main() -> Result<(), bfm::Error> {
    let client = Client::builder("http://127.0.0.1:8787")
        .namespace("team")
        .build()?;

    client
        .memories()
        .write(&Write::new(
            "Use PostgreSQL for the project datastore.",
            "decision",
        ))
        .await?;

    let recall = client
        .recalls()
        .run(&Recall::new("Which datastore do we use?").with_memories(true))
        .await?;

    println!("{}", recall.context);
    for memory in recall.memories.unwrap_or_default() {
        println!("{}  {}", memory.id, memory.content);
    }
    Ok(())
}
```

Writing content the server already holds is not an error: the result has the id of the existing memory and `duplicate: true`. An `idempotency_key` also makes a retry of a changed request safe, so this program can run more than once.

`recall.context` is Markdown packed under a token budget, ready to put in a prompt. The same program is in `examples/recall.rs`.

## Recall options

Only the prompt is required. Set the rest when you need them:

```rust,no_run
use bfm::{Client, Recall};

async fn recall(client: &Client) -> Result<(), bfm::Error> {
    let recall = client
        .recalls()
        .run(
            &Recall::new("What did we decide about caching?")
                .budget_tokens(2000)
                .limit(5)
                .trace(true),
        )
        .await?;

    println!("packed {} memories", recall.included_memories.len());
    if let Some(trace) = recall.trace {
        println!("{} candidates were ranked", trace.ranked.len());
    }
    Ok(())
}
```

A recall that runs out of its semantic budget falls back to text and graph matching and sets `degraded`.

## Namespaces

Pass a namespace to the builder, or get a client for another one. Both share the connection pool:

```rust,no_run
use bfm::{Client, MemoryQuery};

async fn list(client: &Client) -> Result<(), bfm::Error> {
    let other = client.with_namespace("research");
    let page = other.memories().list(&MemoryQuery::new().limit(20)).await?;
    for memory in page.items {
        println!("{}  {}", memory.id, memory.content);
    }
    Ok(())
}
```

Without a namespace the server uses its default.

## Ingest

Hand items to the queue and return at once. Send an external id so a retry is safe:

```rust,no_run
use bfm::{Client, Item, Kind};
use serde_json::json;

async fn ingest(client: &Client) -> Result<(), bfm::Error> {
    let item = Item::new(
        "billing",
        Kind::Fact,
        json!({"content": "The invoice export runs nightly at 02:00.", "category": "fact"}),
    )
    .external_id("inv-1");

    let result = client.ingest().send(&item).await?;
    println!("accepted {}, rejected {}", result.accepted, result.rejected);
    Ok(())
}
```

A full queue returns `ErrorKind::RateLimited` with the wait in `Error::retry_after`.

## Errors

Every call returns `Result<T, bfm::Error>`. Match on `error.kind()`:

| Kind | When |
| --- | --- |
| `InvalidRequest`, `NotFound`, `Conflict`, `TooLarge`, `RateLimited`, `CursorInvalid`, `Unavailable`, `Internal` | The server answered with the error code of the same name. |
| `Unauthenticated`, `Forbidden` | The token is missing, invalid or not allowed. |
| `NotAvailableOnEdition` | The call belongs to the hosted edition and this server is the local one. |
| `Config` | The client settings are invalid. Nothing was sent. |
| `Transport`, `Timeout` | No usable response arrived. `request_sent()` says whether the request may have reached the server. |
| `Decode` | The response did not match the expected shape. |

`Display` and `Debug` never include a response body, a token or a prompt. `error.message()` returns the server's own message if you choose to show it.

A request body over 1,000,000 bytes fails with `TooLarge` before it is sent. Each call times out after 30 seconds; change it with `ClientBuilder::timeout` or `Client::with_timeout`.

## Hosted edition

The local server needs no token. A hosted server does: pass it with `ClientBuilder::bearer`. Calls that only exist on the hosted edition are not in this crate yet.

## Compatibility

The client is written against the HTTP API described in `contracts/openapi.json`, taken from the BFM server commit recorded in `contracts/bfm.json`. It covers health, namespaces, memories, recalls, turns and ingest. Other routes are not in the client yet.

Versions before 1.0 can change the public API in a minor release.

## License

MIT. See `LICENSE`.
