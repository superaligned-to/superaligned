# @superaligned/sdk

TypeScript client for the [Superaligned](https://github.com/superaligned-to/superaligned) HTTP API. Use `createClient` for direct `async`/`await` calls or `makeSuperalignedClient` for native [Effect](https://effect.website) pipelines.

Install with `pnpm add @superaligned/sdk` (or `npm install @superaligned/sdk`). Requires Node 24+ and has one runtime dependency (`effect`).

## Quickstart

Start a local server (`superaligned serve`) or pass your Personal Cloud URL (`https://app.superaligned.to`) and `bearer` API key:

```ts
import { createClient } from '@superaligned/sdk'

const client = createClient({
  baseUrl: process.env.SUPERALIGNED_URL ?? 'http://127.0.0.1:8787',
})

await client.remember({
  content: 'Use PostgreSQL for the primary application database.',
  type: 'decision',
  idempotencyKey: 'datastore-decision',
})

const recall = await client.recall('Which database do we use?')
console.log(recall.context)
```

`recall` returns packed `context` ready for a prompt plus `includedMemories`. Pass an object (`{ prompt, trace: true, withMemories: true, limit: 8, budgetTokens: 2000 }`) to shape retrieval or scope by `workspace` / `graph`.

With Effect (`makeSuperalignedClient`):

```ts
import { makeSuperalignedClient } from '@superaligned/sdk'
import { Effect } from 'effect'

const program = Effect.gen(function* () {
  const client = yield* makeSuperalignedClient({
    baseUrl: process.env.SUPERALIGNED_URL ?? 'http://127.0.0.1:8787',
  })

  yield* client.remember({
    content: 'Use PostgreSQL for the primary application database.',
    type: 'decision',
    idempotencyKey: 'datastore-decision',
  })

  const recall = yield* client.recall('Which database do we use?')
  console.log(recall.context)
})

await Effect.runPromise(program)
```

A `remember` call for content the graph already holds deduplicates cleanly. Passing `idempotencyKey` makes retries safe replays.

## Failures

Every Effect method returns `Effect<A, SuperalignedError>` (and `createClient` rejects with the same tagged `SuperalignedError`). Handle specific tags and let the rest propagate:

```ts
import { makeSuperalignedClient } from '@superaligned/sdk'
import { Effect } from 'effect'

const program = Effect.gen(function* () {
  const client = yield* makeSuperalignedClient({
    baseUrl: process.env.SUPERALIGNED_URL ?? 'http://127.0.0.1:8787',
    timeoutMs: 5_000,
  })

  const recall = yield* client.recall('Which database do we use?').pipe(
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

An error's message never contains the bearer token, a request body, or a prompt.

## What it covers

All elemental verbs live directly on the client (matching Superaligned's CLI and MCP tools) and target the client's default graph (`'default'`, configurable via `{ graph: 'work' }` or `client.graph('work')`):

| Surface                  | Methods                                                                                                                                                 |
| ------------------------ | ------------------------------------------------------------------------------------------------------------------------------------------------------- |
| Memories & retrieval     | `remember`, `recall`, `search`, `get`, `getEdge`, `list`, `listEdges`, `update`, `correct`, `retract`, `forget`                                         |
| Graph & entities         | `link`, `neighbors`, `createEntity`, `closeEntity`, `batch`, `graph(name)`                                                                              |
| Graph admin & ontologies | `graphs.list`, `create`, `get`, `delete`, `stats`, `gc`, `ontology.{export,bind,import}`, low-level `nodes`/`edges`/`apply`/`query`/`traverse`/`recall` |
| Health                   | `health()`                                                                                                                                              |

Every call accepts `{ timeoutMs, signal, onBehalfOf }` (`BFM-On-Behalf-Of` delegation is also configurable at client creation). Interrupting an Effect fiber aborts the underlying request. The client makes one request per call, with no retries, polling, or logging.

## ACLP

Pair `@superaligned/sdk/aclp` with [`@superaligned/aclp`](https://github.com/superaligned-to/aclp-sdk) ([ACLP protocol](https://github.com/superaligned-to/aclp)) to serve `input.submitted` recalls and optional turn capture or compaction flush callbacks:

```ts
import { once } from 'node:events'
import { createClient as createAclpClient, createServer } from '@superaligned/aclp'
import { createClient } from '@superaligned/sdk'
import { contextResult, createAclpMemoryHandler } from '@superaligned/sdk/aclp'

const memory = createClient({
  baseUrl: process.env.SUPERALIGNED_URL ?? 'http://127.0.0.1:8787',
})

const server = createServer(createAclpMemoryHandler(memory))
server.listen(0, '127.0.0.1')
await once(server, 'listening')

const address = server.address()
if (address === null || typeof address === 'string') {
  throw new Error('expected a TCP listener')
}

try {
  const aclp = createAclpClient({ url: `http://127.0.0.1:${address.port}/aclp` })
  const reply = await aclp.request(
    'input.submitted',
    {
      sessionId: 'session-1',
      content: [{ type: 'text', text: 'Which database do we use?' }],
    },
    contextResult,
  )
  console.log(reply.context.map((item) => item.content).join('\n'))
} finally {
  await new Promise<void>((resolve, reject) => {
    server.close((error) => (error ? reject(error) : resolve()))
  })
}
```

`@superaligned/sdk/aclp` has no required runtime dependency on `@superaligned/aclp` and exports `CONTEXT_RESULT_SCHEMA`, `contextResult`, `recallContext`, `recallContextEffect`, `applyFact`, `applyFactEffect`, and `createAclpMemoryHandler` (aliased as `createMemoryCallbacks`). For custom agent frameworks:

- **Mastra**: call `recallContext(client, { sessionId, content: [{ type: 'text', text: prompt }] })` inside an input processor and `client.remember(...)` from an output processor or tool.
- **ElizaOS**: wrap `recallContext` in a `Provider.get` implementation and call `client.remember(...)` from an `Evaluator`.

## Compatibility

Schemas follow `docs/openapi.json` (vendored in `contracts/` and verified by contract tests). The package is `0.x`: minor releases may adjust the API. Unknown response fields are ignored.

Exports: `createClient`, `makeSuperalignedClient` (`makeBfmClient` compat alias), and `runPromise` from `@superaligned/sdk`; ACLP helpers from `@superaligned/sdk/aclp`; Effect schemas from `@superaligned/sdk/schemas`; error classes from `@superaligned/sdk/errors`.
