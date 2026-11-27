# @superaligned/bfm

TypeScript client for the BFM HTTP API, built on [Effect](https://effect.website). Write memories, recall them with a prompt, and send turns and items for BFM to extract from.

The package is not on npm yet. It needs Node 24 or newer and one runtime dependency, `effect`.

## Recall

Start a BFM server, then write a memory and recall it with a prompt:

```ts
import { makeBfmClient } from '@superaligned/bfm'
import { Effect } from 'effect'

const program = Effect.gen(function* () {
  const bfm = yield* makeBfmClient({
    baseUrl: process.env.BFM_URL ?? 'http://127.0.0.1:8787',
  })

  yield* bfm.memories.write({
    content: 'Use PostgreSQL for the project datastore.',
    category: 'decision',
    idempotencyKey: 'datastore-decision',
  })

  const recall = yield* bfm.recalls.run({ prompt: 'Which datastore do we use?' })
  console.log(recall.context)
})

await Effect.runPromise(program)
```

`recalls.run` returns the packed `context` to put in a prompt, the `includedMemories` it came from, and a `degraded` flag that is `true` when part of the search, such as the embedding provider, was unavailable. Pass `trace: true` to get the ranking, `withMemories: true` to get the memory text, and `limit`, `budgetTokens` or `minScore` to shape the result.

The same call without Effect:

```ts
import { makeBfmClient, runPromise } from '@superaligned/bfm'

const bfm = await runPromise(
  makeBfmClient({ baseUrl: process.env.BFM_URL ?? 'http://127.0.0.1:8787' }),
)

await runPromise(
  bfm.memories.write({
    content: 'Use PostgreSQL for the project datastore.',
    category: 'decision',
    idempotencyKey: 'datastore-decision',
  }),
)

const recall = await runPromise(bfm.recalls.run({ prompt: 'Which datastore do we use?' }))
console.log(recall.context)
```

`runPromise` resolves with the value, or rejects with the typed failure described below.

Writing content the server already holds is not an error: it answers with the id of the existing memory and `duplicate: true`. The `idempotencyKey` also makes a retry of a changed request safe, so the examples above can run more than once.

## Failures

Every method returns `Effect<A, BfmError>`. Each failure has a `_tag`, so you can handle one kind and let the rest through:

```ts
import { makeBfmClient } from '@superaligned/bfm'
import { Effect } from 'effect'

const program = Effect.gen(function* () {
  const bfm = yield* makeBfmClient({
    baseUrl: process.env.BFM_URL ?? 'http://127.0.0.1:8787',
    timeoutMs: 5_000,
  })

  const recall = yield* bfm.recalls.run({ prompt: 'Which datastore do we use?' }).pipe(
    Effect.catchTags({
      Unavailable: () => Effect.succeed(undefined),
      TimeoutError: () => Effect.succeed(undefined),
    }),
  )

  console.log(
    recall === undefined ? 'recall is unavailable, continuing without it' : recall.context,
  )
})

await Effect.runPromise(program)
```

| Tag                                                                   | Meaning                                                                                                  |
| --------------------------------------------------------------------- | -------------------------------------------------------------------------------------------------------- |
| `InvalidRequest`, `NotFound`, `Conflict`, `TooLarge`, `CursorInvalid` | The server refused the request. `TooLarge` also covers a body over 1,000,000 bytes, which is never sent. |
| `Unauthenticated`, `Forbidden`                                        | The server needs a bearer token, or refused the one sent.                                                |
| `RateLimited`                                                         | The queue or a rate limit is full. `retryAfterSeconds` holds the `Retry-After` value.                    |
| `Unavailable`, `Internal`                                             | The server could not serve the request.                                                                  |
| `ConfigError`                                                         | The client options are invalid. Reported before any request.                                             |
| `TransportError`, `TimeoutError`, `CancelledError`                    | No usable response. `sent` says whether the request left the client.                                     |
| `DecodeError`                                                         | The response did not match the expected shape.                                                           |

An error's message never contains the bearer token, a request body or a prompt.

## What it covers

| Group      | Methods                                                                                                                                                                                   |
| ---------- | ----------------------------------------------------------------------------------------------------------------------------------------------------------------------------------------- |
| `health`   | `health()`                                                                                                                                                                                |
| `memories` | `write`, `list`, `search`, `get`, `update`, `link`, `forget`                                                                                                                              |
| `recalls`  | `run`, `list`, `feedback`                                                                                                                                                                 |
| `turns`    | `send`                                                                                                                                                                                    |
| `ingest`   | `send`, one item or a batch                                                                                                                                                               |
| `graphs`   | Catalog CRUD, `nodes`, `edges`, `mutate`, `vectors`, `search`, `query`, `ontology`, `projections`, `aliases`, `sourceTurns`, `corrections`, `extraction`, `traverse`, `paths`, `pagerank` |

`memories.write` takes `sources`, where the claim came from, and `links`, edges to stored memories. `memories.update` merges keys into one memory's `structuredAttributes`: a string sets a key and `null` removes it. `memories.link` adds links to a stored memory, so a link back to a memory written later can close a cycle; a link it already holds is kept. `memories.get` also returns a replaced memory, with `frontmatter.status` `superseded` and `frontmatter.supersededBy` naming its successor.

`memories.search` needs an embedding provider configured on the server. The other server routes, such as the ingest log, the ingest queue, imports and the settings, are not in this client yet.

A call takes `timeoutMs` (30 seconds by default), an optional `onBehalfOf` token id for `BFM-On-Behalf-Of` delegation (also configurable on `makeBfmClient`), and an `AbortSignal` as `signal`. Interrupting the fiber aborts the request. The client makes one request per call, with no retries, polling or logging.

## Compatibility

The schemas follow the server's `docs/openapi.json`, copied into `contracts/` with the commit and hash recorded in `contracts/bfm.json` and checked by the tests. The package is `0.x`: a minor release may change the API. Unknown fields in a response are dropped.

Exports: the client and `runPromise` from `@superaligned/bfm`, the schemas from `@superaligned/bfm/schemas`, the error classes from `@superaligned/bfm/errors`.
