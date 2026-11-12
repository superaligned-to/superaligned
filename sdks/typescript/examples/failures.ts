import { makeBfmClient } from '@superaligned-to/bfm'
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
