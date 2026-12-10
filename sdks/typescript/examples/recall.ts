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
