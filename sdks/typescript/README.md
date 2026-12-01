# @superaligned/sdk

TypeScript client for the Superaligned HTTP API, built on [Effect](https://effect.website). Apply graphs and recall with a prompt.

The package is not on npm yet. It needs Node 24 or newer and one runtime dependency, `effect`.

## Recall

Start a Superaligned server (`superaligned serve`), then write a memory and recall it with a prompt:

```ts
import { makeSuperalignedClient } from '@superaligned/sdk'
import { Effect } from 'effect'

const program = Effect.gen(function* () {
  const client = yield* makeSuperalignedClient({
    baseUrl: process.env.BFM_URL ?? 'http://127.0.0.1:8787',
  })

  yield* client.graphs.apply('default', {
    idempotency_key: 'datastore-decision',
    operations: [
      { op: 'write', content: 'Use PostgreSQL for the project datastore.', category: 'decision' },
    ],
  })

  const recall = yield* client.recalls.run({ prompt: 'Which datastore do we use?' })
  console.log(recall.context)
})

await Effect.runPromise(program)
```

`recalls.run` returns the packed `context` to put in a prompt and the `includedMemories` it came from. Pass `trace: true` to get the ranking, `withMemories: true` to get the memory text, and `limit`, `budgetTokens` or `minScore` to shape the result.

The same call without Effect:

```ts
import { makeSuperalignedClient, runPromise } from '@superaligned/sdk'

const client = await runPromise(
  makeSuperalignedClient({ baseUrl: process.env.BFM_URL ?? 'http://127.0.0.1:8787' }),
)

await runPromise(
  client.graphs.apply('default', {
    idempotency_key: 'datastore-decision',
    operations: [
      { op: 'write', content: 'Use PostgreSQL for the project datastore.', category: 'decision' },
    ],
  }),
)

const recall = await runPromise(client.recalls.run({ prompt: 'Which datastore do we use?' }))
console.log(recall.context)
```

`runPromise` resolves with the value, or rejects with the typed failure described below.

A `write` of content the graph already holds is not an error: its result names the memory it kept. The `idempotency_key` makes a retry of the same batch a replay, so the examples above can run more than once.

## Failures

Every method returns `Effect<A, SuperalignedError>`. Each failure has a `_tag`, so you can handle one kind and let the rest through:

```ts
import { makeSuperalignedClient } from '@superaligned/sdk'
import { Effect } from 'effect'

const program = Effect.gen(function* () {
  const client = yield* makeSuperalignedClient({
    baseUrl: process.env.BFM_URL ?? 'http://127.0.0.1:8787',
    timeoutMs: 5_000,
  })

  const recall = yield* client.recalls.run({ prompt: 'Which datastore do we use?' }).pipe(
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

| Group     | Methods                                                                                      |
| --------- | -------------------------------------------------------------------------------------------- |
| `health`  | `health()`                                                                                   |
| `recalls` | `run`                                                                                        |
| `graphs`  | Catalog CRUD, `nodes`, `edges`, `apply`, `search`, `query`, `ontology`, `traverse`, `recall` |

`graphs.apply` applies one atomic batch. A `write` operation takes `sources`, where the claim came from, and `links`, edges to stored memories; `add_links` and `update_attributes` change a stored memory in the same batch.

A call takes `timeoutMs` (30 seconds by default), an optional `onBehalfOf` token id for `BFM-On-Behalf-Of` delegation (also configurable on `makeSuperalignedClient`), and an `AbortSignal` as `signal`. Interrupting the fiber aborts the request. The client makes one request per call, with no retries, polling or logging.

## Compatibility

The schemas follow the server's `docs/openapi.json`, copied into `contracts/` with the commit and hash recorded in `contracts/bfm.json` and checked by the tests. The package is `0.x`: a minor release may change the API. Unknown fields in a response are dropped.

Exports: the client (`makeSuperalignedClient`, with `makeBfmClient` compat alias) and `runPromise` from `@superaligned/sdk`, the schemas from `@superaligned/sdk/schemas`, the error classes from `@superaligned/sdk/errors`.
