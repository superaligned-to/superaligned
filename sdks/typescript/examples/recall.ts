import { makeSuperalignedClient } from '@superaligned/sdk'
import { Effect } from 'effect'

const program = Effect.gen(function* () {
  const client = yield* makeSuperalignedClient({
    baseUrl: process.env.SUPERALIGNED_URL ?? 'http://127.0.0.1:8787',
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
