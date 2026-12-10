import { makeSuperalignedClient, runPromise } from '@superaligned/sdk'

const client = await runPromise(
  makeSuperalignedClient({ baseUrl: process.env.SUPERALIGNED_URL ?? 'http://127.0.0.1:8787' }),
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
