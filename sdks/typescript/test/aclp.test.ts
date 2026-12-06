import { once } from 'node:events'
import { createClient, createServer } from '@superaligned/aclp'
import { Effect } from 'effect'
import { describe, expect, it } from 'vitest'
import {
  applyFact,
  buildContextItems,
  type CapturedTurn,
  CONTEXT_RESULT_SCHEMA,
  contextResult,
  createAclpMemoryHandler,
  createMemoryCallbacks,
  extractPrompt,
  extractWorkspace,
  type FlushEvent,
  isContextReply,
  isFillerPrompt,
  recallContext,
  recallContextEffect,
} from '../src/aclp.ts'
import { makeSuperalignedClient, runPromise } from '../src/index.ts'
import { json, mockFetch } from './mock-fetch.ts'

const recallPayload = (memories?: readonly { id: string; content: string }[], context = '') => ({
  context,
  truncated: false,
  includedMemories: (memories ?? []).map((m) => ({ id: m.id })),
  omitted: [],
  settings: {},
  ...(memories === undefined ? {} : { memories }),
})

const sequence = (replies: Response[]) => {
  let index = 0
  return mockFetch(() => {
    const reply = replies[index]
    index += 1
    if (reply === undefined) {
      throw new Error('unexpected extra fetch call')
    }
    return reply
  })
}

describe('aclp helpers', () => {
  it('validates ContextReply shapes against CONTEXT_RESULT_SCHEMA', () => {
    expect(CONTEXT_RESULT_SCHEMA.required).toEqual(['context'])
    expect(CONTEXT_RESULT_SCHEMA.additionalProperties).toBe(false)
    expect(isContextReply({ context: [] })).toBe(true)
    expect(isContextReply({ context: [{ id: 'mem-1', content: 'fact' }] })).toBe(true)
    expect(isContextReply({ context: [{ content: 'fact without id' }] })).toBe(true)
    expect(isContextReply({ context: [{ id: '', content: 'empty id' }] })).toBe(false)
    expect(isContextReply({ context: [{ content: 'x', extra: 1 }] })).toBe(false)
    expect(isContextReply({ context: [], extra: true })).toBe(false)
    expect(isContextReply('not an object')).toBe(false)
  })

  it('extracts prompts, workspaces, and identifies filler', () => {
    expect(
      extractPrompt({
        sessionId: 's1',
        content: [
          { type: 'text', text: 'first line' },
          { type: 'image' },
          { type: 'text', text: 'second line' },
        ],
      }),
    ).toBe('first line\nsecond line')

    expect(extractWorkspace({ repo: 'atlas', cwd: '/w/other' })).toBe('atlas')
    expect(extractWorkspace({ cwd: '/w/atlas/' })).toBe('atlas')
    expect(extractWorkspace({})).toBeUndefined()

    expect(isFillerPrompt('   ')).toBe(true)
    expect(isFillerPrompt('<task-notification>done</task-notification>')).toBe(true)
    expect(isFillerPrompt('okay thanks please continue')).toBe(true)
    expect(isFillerPrompt('Where does the amber renderer deploy?')).toBe(false)
  })

  it('caps context items by count and UTF-8 byte budget', () => {
    const many = Array.from({ length: 12 }, (_, i) => ({ id: `m${i}`, content: 'ok' }))
    expect(buildContextItems(many, { maxItems: 4, maxBytes: 8192 })).toHaveLength(4)

    const big = [
      { id: 'a', content: 'x'.repeat(300) },
      { id: 'b', content: 'y'.repeat(300) },
    ]
    expect(buildContextItems(big, { maxItems: 8, maxBytes: 400 })).toHaveLength(1)
    expect(buildContextItems([{ id: '', content: 'anon' }])).toEqual([{ content: 'anon' }])
  })

  it('runs recallContext and recallContextEffect against default and named graphs', async () => {
    const mock = sequence([
      json(recallPayload([{ id: 'mem-1', content: 'Use PostgreSQL for the project datastore.' }])),
      json(recallPayload([{ id: 'mem-2', content: 'Deploy via Coolify.' }])),
    ])
    const client = await runPromise(
      makeSuperalignedClient({ baseUrl: 'http://bfm.test', fetch: mock.fetch }),
    )

    const reply = await recallContext(client, {
      sessionId: 's1',
      content: [{ type: 'text', text: 'Which datastore do we use?' }],
      structuredContent: { repo: 'atlas' },
    })
    expect(reply).toEqual({
      context: [{ id: 'mem-1', content: 'Use PostgreSQL for the project datastore.' }],
    })
    expect(mock.calls[0]?.url.href).toBe('http://bfm.test/v1/recalls')
    expect(mock.calls[0]?.body).toEqual({
      prompt: 'Which datastore do we use?',
      sessionKey: 's1',
      limit: 8,
      withMemories: true,
      abstain: true,
      workspace: 'atlas',
    })

    const graphReply = await Effect.runPromise(
      recallContextEffect(
        client,
        {
          sessionId: 's1',
          content: [{ type: 'text', text: 'ok' }],
        },
        { graph: 'ops', limit: 3, abstain: false, skipFiller: false },
      ),
    )
    expect(graphReply).toEqual({ context: [{ id: 'mem-2', content: 'Deploy via Coolify.' }] })
    expect(mock.calls[1]?.url.href).toBe('http://bfm.test/v1/graphs/ops/recalls')
    expect(mock.calls[1]?.body).toEqual({
      prompt: 'ok',
      sessionKey: 's1',
      limit: 3,
      withMemories: true,
      abstain: false,
    })
  })

  it('sends abstainFloor only when the caller sets one', async () => {
    const mock = sequence([json(recallPayload([])), json(recallPayload([]))])
    const client = await runPromise(
      makeSuperalignedClient({ baseUrl: 'http://bfm.test', fetch: mock.fetch }),
    )
    const params = { sessionId: 's1', content: [{ type: 'text', text: 'why abstain?' }] }

    await recallContext(client, params)
    expect(mock.calls[0]?.body).not.toHaveProperty('abstainFloor')

    await recallContext(client, params, { abstainFloor: 12 })
    expect(mock.calls[1]?.body).toMatchObject({ abstain: true, abstainFloor: 12 })
  })

  it('skips filler prompts without calling the server', async () => {
    const mock = sequence([])
    const client = await runPromise(
      makeSuperalignedClient({ baseUrl: 'http://bfm.test', fetch: mock.fetch }),
    )

    const reply = await recallContext(client, {
      sessionId: 's1',
      content: [{ type: 'text', text: 'okay thanks' }],
    })
    expect(reply).toEqual({ context: [] })
    expect(mock.calls).toHaveLength(0)
  })

  it('writes facts via applyFact', async () => {
    const mock = sequence([
      json({
        revision: 4,
        idempotent_replay: false,
        results: [{ type: 'written', id: 'mem-9', superseded_ids: [] }],
      }),
    ])
    const client = await runPromise(
      makeSuperalignedClient({ baseUrl: 'http://bfm.test', fetch: mock.fetch }),
    )

    const res = await applyFact(client, {
      graph: 'ops',
      content: 'Use PostgreSQL 18.',
      category: 'decision',
      sessionKey: 's1',
      workspace: 'atlas',
      entityRef: 'project:atlas',
      idempotencyKey: 'k1',
    })
    expect(res.revision).toBe(4)
    expect(mock.calls[0]?.url.href).toBe('http://bfm.test/v1/graphs/ops/apply')
    expect(mock.calls[0]?.body).toEqual({
      idempotency_key: 'k1',
      session_key: 's1',
      operations: [
        {
          op: 'write',
          content: 'Use PostgreSQL 18.',
          category: 'decision',
          session_key: 's1',
          workspace: 'atlas',
          entity_ref: 'project:atlas',
        },
      ],
    })
  })

  it('wires directly into @superaligned/aclp createServer and handles recall, capture, and compaction', async () => {
    expect(createMemoryCallbacks).toBe(createAclpMemoryHandler)
    const mock = sequence([
      json(recallPayload([{ id: 'mem-1', content: 'Deploy behind copper gateway.' }])),
    ])
    const client = await runPromise(
      makeSuperalignedClient({ baseUrl: 'http://bfm.test', fetch: mock.fetch }),
    )

    const captured: CapturedTurn[] = []
    const flushes: FlushEvent[] = []
    const flushedAll = Promise.withResolvers<void>()

    const server = createServer(
      createAclpMemoryHandler(client, {
        onCapture: (turn) => {
          captured.push(turn)
        },
        onFlush: (event) => {
          flushes.push(event)
          if (flushes.length === 2) {
            flushedAll.resolve()
          }
        },
      }),
    )

    server.listen(0, '127.0.0.1')
    await once(server, 'listening')
    const address = server.address()
    if (address === null || typeof address === 'string') {
      throw new Error('expected TCP listener')
    }

    try {
      const aclpClient = createClient({ url: `http://127.0.0.1:${address.port}/aclp` })
      const reply = await aclpClient.request(
        'input.submitted',
        {
          sessionId: 's-live',
          content: [{ type: 'text', text: 'Where does the renderer deploy?' }],
          structuredContent: { repo: 'atlas' },
        },
        contextResult,
      )
      expect(reply).toEqual({
        context: [{ id: 'mem-1', content: 'Deploy behind copper gateway.' }],
      })

      aclpClient.notify('tool.finished', {
        sessionId: 's-live',
        call: { name: 'Write', arguments: { file_path: 'src/a.ts', content: 'secret' } },
        outcome: { status: 'succeeded' },
      })
      aclpClient.notify('model.finished', {
        sessionId: 's-live',
        outcome: {
          status: 'succeeded',
          output: { content: [{ type: 'text', text: 'Updated src/a.ts.' }] },
        },
      })
      aclpClient.notify('context.compaction.requested', {
        sessionId: 's-live',
        reason: 'context window full',
      })
      aclpClient.notify('session.ended', {
        sessionId: 's-live',
      })

      await aclpClient.flush()
      await flushedAll.promise

      expect(captured).toEqual([
        {
          sessionId: 's-live',
          role: 'user',
          content: 'Where does the renderer deploy?',
          event: 'input.submitted',
          workspace: 'atlas',
        },
        {
          sessionId: 's-live',
          role: 'assistant',
          content: 'tool: Write\nfile_path: src/a.ts\nstatus: success',
          event: 'tool.finished',
        },
        {
          sessionId: 's-live',
          role: 'assistant',
          content: 'Updated src/a.ts.',
          event: 'model.finished',
        },
      ])
      expect(flushes).toEqual([
        { sessionId: 's-live', reason: 'context.compaction.requested' },
        { sessionId: 's-live', reason: 'session.ended' },
      ])
    } finally {
      await new Promise<void>((resolve, reject) => {
        server.close((error) => (error ? reject(error) : resolve()))
      })
    }
  })

  it('supports failOpen when Superaligned recall fails', async () => {
    const mock = sequence([
      json({ error: { code: 'unavailable', message: 'down' } }, { status: 503 }),
    ])
    const client = await runPromise(
      makeSuperalignedClient({ baseUrl: 'http://bfm.test', fetch: mock.fetch }),
    )
    const seenErrors: unknown[] = []
    const callbacks = createAclpMemoryHandler(client, {
      failOpen: true,
      onError: (err) => seenErrors.push(err),
    })

    const reply = await callbacks['input.submitted'].handle(
      {
        sessionId: 's-err',
        content: [{ type: 'text', text: 'Where does the renderer deploy?' }],
      },
      {},
    )
    expect(reply).toEqual({ context: [] })
    expect(seenErrors).toHaveLength(1)
  })
})
