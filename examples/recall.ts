import { makeBfmClient } from '@superaligned-to/bfm'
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
