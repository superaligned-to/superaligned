import { once } from 'node:events'
import { createClient, createServer } from '@superaligned/aclp'
import { makeSuperalignedClient, runPromise } from '@superaligned/sdk'
import { contextResult, createAclpMemoryHandler } from '@superaligned/sdk/aclp'

const memory = await runPromise(
  makeSuperalignedClient({ baseUrl: process.env.SUPERALIGNED_URL ?? 'http://127.0.0.1:8787' }),
)

const server = createServer(createAclpMemoryHandler(memory))
server.listen(0, '127.0.0.1')
await once(server, 'listening')

const address = server.address()
if (address === null || typeof address === 'string') {
  throw new Error('expected a TCP listener')
}

try {
  const aclp = createClient({ url: `http://127.0.0.1:${address.port}/aclp` })
  const reply = await aclp.request(
    'input.submitted',
    {
      sessionId: 'session-1',
      content: [{ type: 'text', text: 'Which datastore do we use?' }],
    },
    contextResult,
  )
  console.log(reply.context.map((item) => item.content).join('\n'))
} finally {
  await new Promise<void>((resolve, reject) => {
    server.close((error) => (error ? reject(error) : resolve()))
  })
}
