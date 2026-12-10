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
