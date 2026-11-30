import { makeBfmClient, runPromise } from '@superaligned/bfm'

const bfm = await runPromise(
  makeBfmClient({ baseUrl: process.env.BFM_URL ?? 'http://127.0.0.1:8787' }),
)

await runPromise(
  bfm.graphs.mutate('default', {
    idempotency_key: 'datastore-decision',
    operations: [
      { op: 'write', content: 'Use PostgreSQL for the project datastore.', category: 'decision' },
    ],
  }),
)

const recall = await runPromise(bfm.recalls.run({ prompt: 'Which datastore do we use?' }))
console.log(recall.context)
