import { makeBfmClient, runPromise } from '@superaligned-to/bfm'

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
