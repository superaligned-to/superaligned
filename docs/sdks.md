# SDK examples

Every example does the same three things: connect, write one memory, recall it. Start a server first with `bfm serve`.

| Language   | Package                | Install from a checkout          | Full guide                                      |
| ---------- | ---------------------- | -------------------------------- | ----------------------------------------------- |
| TypeScript | `@superaligned-to/bfm` | `pnpm add ./sdks/typescript`     | [sdks/typescript](../sdks/typescript/README.md) |
| Rust       | crate `bfm`            | `cargo add bfm --path sdks/rust` | [sdks/rust](../sdks/rust/README.md)             |
| Python     | `bfm`                  | `pip install ./sdks/python`      | [sdks/python](../sdks/python/README.md)         |

None is published yet.

## TypeScript

```ts
import { makeBfmClient, runPromise } from "@superaligned-to/bfm";

// 1. Connect
const bfm = await runPromise(
  makeBfmClient({ baseUrl: "http://127.0.0.1:8787", namespace: "team" }),
);

// 2. Write a memory
await runPromise(
  bfm.memories.write({
    content: "Use PostgreSQL for the project datastore.",
    category: "decision",
    idempotencyKey: "datastore-decision",
  }),
);

// 3. Recall
const recall = await runPromise(
  bfm.recalls.run({ prompt: "Which datastore do we use?" }),
);
console.log(recall.context);
```

The SDK is built on [Effect](https://effect.website). `runPromise` turns each call into a promise. With Effect, yield the calls inside `Effect.gen` instead.

## Rust

```rust
use bfm::{Client, Recall, Write};

#[tokio::main]
async fn main() -> Result<(), bfm::Error> {
    // 1. Connect
    let client = Client::builder("http://127.0.0.1:8787")
        .namespace("team")
        .build()?;

    // 2. Write a memory
    client
        .memories()
        .write(&Write::new("Use PostgreSQL for the project datastore.", "decision"))
        .await?;

    // 3. Recall
    let recall = client
        .recalls()
        .run(&Recall::new("Which datastore do we use?"))
        .await?;
    println!("{}", recall.context);
    Ok(())
}
```

## Python

```python
from bfm import Client

# 1. Connect
with Client("http://127.0.0.1:8787", namespace="team") as client:
    # 2. Write a memory
    client.memories.write(
        "Use PostgreSQL for the project datastore.",
        "decision",
        idempotency_key="datastore-decision",
    )

    # 3. Recall
    recall = client.recalls.run("Which datastore do we use?")
    print(recall.context)
```

For asyncio, use `AsyncClient` with `async with` and `await` each call. The method names are the same.

## What a recall returns

| Field                 | Meaning                                                                    |
| --------------------- | -------------------------------------------------------------------------- |
| `context`             | Markdown packed under a token budget, ready to put in a prompt             |
| memories (on request) | The memories it was built from, with ids and text                          |
| `degraded`            | `true` when part of the search was unavailable, such as the embedding call |

Writing content the server already holds is not an error. It answers with the id of the existing memory and `duplicate: true`, and an idempotency key makes a retry safe.

## Options

| Option                | Where              | Effect                                          |
| --------------------- | ------------------ | ----------------------------------------------- |
| `namespace`           | client or any call | Which store to use; a call overrides the client |
| `trace`               | recall             | Return the ranking behind the context           |
| token budget, `limit` | recall             | Shape how much context comes back               |
| `asOf`                | recall (HTTP API)  | Recall what was believed at an instant          |
