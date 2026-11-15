# SDKs

| Language   | Package                | Install                          | Guide                                           |
| ---------- | ---------------------- | -------------------------------- | ----------------------------------------------- |
| Rust       | `bfm` on crates.io     | `cargo add bfm`                  | [sdks/rust](../sdks/rust/README.md)             |
| TypeScript | `@superaligned-to/bfm` | `pnpm add ./sdks/typescript`     | [sdks/typescript](../sdks/typescript/README.md) |
| Python     | `bfm`                  | `pip install ./sdks/python`      | [sdks/python](../sdks/python/README.md)         |

Only the Rust SDK is published so far. Each example links two facts to the same
entity and asks a question that only the link answers. For turns, document
ingest and the graph, see [api.md](api.md) and the Rust guide.

## Rust

```rust
use bfm::{Client, Recall, Write};

#[tokio::main]
async fn main() -> Result<(), bfm::Error> {
    let bfm = Client::builder("http://127.0.0.1:8787").namespace("team").build()?;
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
import { makeBfmClient, runPromise } from "@superaligned-to/bfm";

const bfm = await runPromise(makeBfmClient({ baseUrl: "http://127.0.0.1:8787", namespace: "team" }));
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

with Client("http://127.0.0.1:8787", namespace="team") as bfm:
    bfm.memories.write("Orbit stores everything in PostgreSQL 18.", "decision", entity_ref="project:orbit")
    bfm.memories.write("Orbit deploys go through Coolify.", "fact", entity_ref="project:orbit")
    print(bfm.recalls.run("How do we ship Orbit?").context)
```

`AsyncClient` has the same methods for asyncio.

## What a recall returns

| Field                 | Meaning                                                              |
| --------------------- | -------------------------------------------------------------------- |
| `context`             | Markdown packed under a token budget, ready to put in a prompt       |
| memories (on request) | The memories it was built from, with ids and text                    |
| `degraded`            | `true` when part of the search was unavailable, such as embeddings   |

Writing content the server already holds is not an error: it returns the
existing id with `duplicate: true`.
