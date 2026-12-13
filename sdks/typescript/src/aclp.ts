import { Effect } from 'effect'
import type { SuperalignedClient, SuperalignedPromiseClient } from './client.ts'
import type { RequestOptions } from './config.ts'
import type { SuperalignedError } from './errors.ts'
import { runPromise } from './promise.ts'
import type { ApplyBatchRequest, ApplyBatchResponse, RecallRequest } from './schemas/index.ts'

type AnyClient = SuperalignedClient | SuperalignedPromiseClient

const toEffectClient = (client: AnyClient): SuperalignedClient =>
  'effect' in client ? client.effect : client

export const DEFAULT_MAX_ITEMS = 8
export const DEFAULT_MAX_BYTES = 8192

const FILLER_WORDS = new Set([
  'again',
  'alright',
  'and',
  'anything',
  'carry',
  'continue',
  'doing',
  'done',
  'else',
  'going',
  'good',
  'great',
  'just',
  'keep',
  'next',
  'now',
  'okay',
  'please',
  'proceed',
  'right',
  'same',
  'still',
  'sure',
  'thank',
  'thanks',
  'that',
  'the',
  'then',
  'this',
  'what',
  'whatever',
  'with',
  'yeah',
  'yes',
  'you',
  'your',
])

const MUTATING_TOOLS = new Set([
  'write',
  'edit',
  'multiedit',
  'bash',
  'apply_patch',
  'exec_command',
  'patch',
  'shell',
  'exec',
  'process',
  'message',
  'browser',
  'memory_write',
  'memory_set',
  'canvas',
  'cron',
  'nodes',
  'gateway',
  'sessions_send',
  'sessions_spawn',
  'run_shell_command',
  'write_file',
  'replace',
  'run_command',
  'write_code',
  'write_to_file',
  'replace_file_content',
  'multi_replace_file_content',
  'send_command_input',
  'execute_command',
  'replace_in_file',
  'run_commands',
  'apply_diff',
  'insert_content',
  'search_and_replace',
  'fs_write',
  'execute_bash',
  'str_replace',
  'str_replace_editor',
  'file_editor',
  'terminal',
  'execute_ipython_cell',
  'execute_code',
  'create_new_file',
  'edit_existing_file',
  'single_find_and_replace',
  'multi_edit',
  'run_terminal_command',
  'run_terminal_cmd',
  'str-replace-editor',
  'save-file',
  'remove-files',
  'launch-process',
  'write-process',
  'notebookedit',
  'strreplace',
  'delete',
  'delete_file',
  'edit_file',
  'create_file',
  'create',
  'execute',
  'applypatch',
  'shell_command',
  'local_shell',
  'write_stdin',
  'replace_string_in_file',
  'insert_edit_into_file',
  'run_in_terminal',
  'powershell',
  'developer__text_editor',
  'developer__shell',
  'text_editor',
])

const SUMMARY_KEYS = [
  'file_path',
  'filePath',
  'path',
  'command',
  'description',
  'pattern',
  'action',
  'url',
  'channel',
  'cmd',
  'command_line',
  'CommandLine',
  'TargetFile',
  'filepath',
  'file_paths',
] as const
const PATH_KEYS = new Set<string>(['path', 'file_path', 'filePath', 'file_paths'])

export interface AclpTextContent {
  readonly type: 'text'
  readonly text: string
}

export type AclpContentBlock = AclpTextContent | { readonly type: string }

export interface AclpCallContext {
  readonly client?: string | undefined
}

export interface AclpInputSubmittedParams {
  readonly sessionId: string
  readonly runId?: string | undefined
  readonly agentId?: string | undefined
  readonly content: readonly AclpContentBlock[]
  readonly structuredContent?: unknown
}

export interface AclpObservedToolCall {
  readonly id?: string | undefined
  readonly name: string
  readonly arguments?: unknown
}

export interface AclpToolCompletion {
  readonly status: 'succeeded' | 'failed' | 'cancelled' | 'denied' | 'unknown'
}

export interface AclpToolFinishedParams {
  readonly sessionId: string
  readonly runId?: string | undefined
  readonly agentId?: string | undefined
  readonly call: AclpObservedToolCall
  readonly outcome: AclpToolCompletion
}

export interface AclpModelOutput {
  readonly content: readonly AclpContentBlock[]
  readonly structuredContent?: unknown
  readonly calls?: readonly unknown[] | undefined
}

export interface AclpModelCompletion {
  readonly status: 'succeeded' | 'failed' | 'cancelled'
  readonly output?: AclpModelOutput | undefined
}

export interface AclpModelFinishedParams {
  readonly sessionId: string
  readonly runId?: string | undefined
  readonly agentId?: string | undefined
  readonly outcome: AclpModelCompletion
}

export interface AclpSessionEndedParams {
  readonly sessionId: string
  readonly runId?: string | undefined
  readonly agentId?: string | undefined
  readonly reason?: string | undefined
}

export interface AclpContextCompactionRequestedParams {
  readonly sessionId: string
  readonly runId?: string | undefined
  readonly agentId?: string | undefined
  readonly reason?: string | undefined
}

export interface ContextItem {
  readonly id?: string
  readonly content: string
}

export interface ContextReply {
  readonly context: ContextItem[]
}

export interface AclpResult<Value> {
  readonly schema: object | boolean
  readonly validate: (value: unknown) => value is Value
}

export interface AclpCallback<Params> {
  readonly handle: (params: Params, context: AclpCallContext) => unknown | Promise<unknown>
  readonly result?: AclpResult<unknown>
}

export interface AclpMemoryCallbacks {
  readonly 'input.submitted': AclpCallback<AclpInputSubmittedParams>
  readonly 'tool.finished'?: AclpCallback<AclpToolFinishedParams>
  readonly 'model.finished'?: AclpCallback<AclpModelFinishedParams>
  readonly 'session.ended'?: AclpCallback<AclpSessionEndedParams>
  readonly 'context.compaction.requested'?: AclpCallback<AclpContextCompactionRequestedParams>
}

export interface RecallContextOptions {
  readonly graph?: string
  readonly limit?: number
  readonly maxItems?: number
  readonly maxBytes?: number
  readonly skipFiller?: boolean
  readonly workspace?: string
  readonly requestOptions?: RequestOptions
}

export interface CapturedTurn {
  readonly sessionId: string
  readonly role: 'user' | 'assistant'
  readonly content: string
  readonly event: 'input.submitted' | 'model.finished' | 'tool.finished'
  readonly workspace?: string
}

export type FlushReason = 'session.ended' | 'context.compaction.requested'

export interface FlushEvent {
  readonly sessionId: string
  readonly reason: FlushReason
}

export interface ApplyFactInput {
  readonly content: string
  readonly category?: string
  readonly graph?: string
  readonly sessionKey?: string
  readonly workspace?: string
  readonly entityRef?: string
  readonly idempotencyKey?: string
}

export interface AclpMemoryHandlerOptions extends RecallContextOptions {
  readonly onCapture?: (turn: CapturedTurn, context: AclpCallContext) => void | Promise<void>
  readonly onFlush?: (event: FlushEvent, context: AclpCallContext) => void | Promise<void>
  readonly failOpen?: boolean
  readonly onError?: (error: unknown) => void
}

export const CONTEXT_RESULT_SCHEMA = {
  type: 'object',
  properties: {
    context: {
      type: 'array',
      items: {
        type: 'object',
        properties: {
          id: { type: 'string', minLength: 1 },
          content: { type: 'string' },
        },
        required: ['content'],
        additionalProperties: false,
      },
    },
  },
  required: ['context'],
  additionalProperties: false,
} as const

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === 'object' && value !== null && !Array.isArray(value)

const isTextBlock = (block: AclpContentBlock): block is AclpTextContent =>
  block.type === 'text' && 'text' in block && typeof block.text === 'string'

const isContextItem = (value: unknown): value is ContextItem => {
  if (!isRecord(value)) {
    return false
  }
  const keys = Object.keys(value)
  for (const key of keys) {
    if (key !== 'id' && key !== 'content') {
      return false
    }
  }
  if (typeof value.content !== 'string') {
    return false
  }
  if ('id' in value && (typeof value.id !== 'string' || value.id.length === 0)) {
    return false
  }
  return true
}

export const isContextReply = (value: unknown): value is ContextReply => {
  if (!isRecord(value)) {
    return false
  }
  const keys = Object.keys(value)
  if (keys.length !== 1 || keys[0] !== 'context') {
    return false
  }
  if (!Array.isArray(value.context)) {
    return false
  }
  return value.context.every(isContextItem)
}

export const contextResult: AclpResult<ContextReply> = {
  schema: CONTEXT_RESULT_SCHEMA,
  validate: isContextReply,
}

export const extractPrompt = (params: AclpInputSubmittedParams): string =>
  params.content
    .filter(isTextBlock)
    .map((block) => block.text)
    .join('\n')

const basename = (path: string): string | undefined => {
  const parts = path.split('/')
  for (let i = parts.length - 1; i >= 0; i -= 1) {
    const part = parts[i]
    if (part !== undefined && part.length > 0) {
      return part
    }
  }
  return undefined
}

const trimmedField = (record: Record<string, unknown>, key: string): string | undefined => {
  const raw = record[key]
  if (typeof raw !== 'string') {
    return undefined
  }
  const trimmed = raw.trim()
  return trimmed.length > 0 ? trimmed : undefined
}

export const extractWorkspace = (structuredContent: unknown): string | undefined => {
  if (!isRecord(structuredContent)) {
    return undefined
  }
  const repo = trimmedField(structuredContent, 'repo')
  if (repo !== undefined) {
    return repo
  }
  const cwd = trimmedField(structuredContent, 'cwd')
  return cwd === undefined ? undefined : basename(cwd)
}

export const isFillerPrompt = (prompt: string): boolean => {
  const trimmed = prompt.trim()
  if (trimmed.length === 0 || trimmed.startsWith('<task-notification')) {
    return true
  }
  const words = trimmed.toLowerCase().split(/[^a-z0-9]+/)
  let informative = 0
  for (const word of words) {
    if (word.length >= 3 && !FILLER_WORDS.has(word)) {
      informative += 1
      if (informative >= 2) {
        return false
      }
    }
  }
  return true
}

export const summarizeToolFinished = (params: AclpToolFinishedParams): string | undefined => {
  const name = params.call.name
  if (!MUTATING_TOOLS.has(name.trim().toLowerCase()) || params.outcome.status === 'denied') {
    return undefined
  }
  const statusMap: Record<Exclude<AclpToolCompletion['status'], 'denied'>, string | undefined> = {
    succeeded: 'success',
    failed: 'failure',
    cancelled: 'cancelled',
    unknown: undefined,
  }
  const status = statusMap[params.outcome.status]
  const lines = [`tool: ${name}`]
  const args = isRecord(params.call.arguments) ? params.call.arguments : undefined
  if (args !== undefined) {
    for (const key of SUMMARY_KEYS) {
      const value = args[key]
      if (typeof value === 'string' && value.length > 0) {
        lines.push(`${key}: ${value}`)
      } else if (PATH_KEYS.has(key) && Array.isArray(value)) {
        for (const entry of value.slice(0, 32)) {
          if (typeof entry === 'string' && entry.length > 0) {
            lines.push(`${key}: ${entry}`)
          }
        }
      }
    }
  }
  if (status !== undefined) {
    lines.push(`status: ${status}`)
  }
  return lines.join('\n')
}

export const extractModelReply = (params: AclpModelFinishedParams): string | undefined => {
  if (params.outcome.status !== 'succeeded' || params.outcome.output === undefined) {
    return undefined
  }
  const output = params.outcome.output
  if (output.calls !== undefined && output.calls.length > 0) {
    return undefined
  }
  const text = output.content
    .filter(isTextBlock)
    .map((block) => block.text)
    .join('\n')
    .trim()
  return text.length > 0 ? text : undefined
}

const utf8Bytes = (text: string): number => new TextEncoder().encode(text).byteLength

export const buildContextItems = (
  items: readonly ContextItem[],
  opts?: { readonly maxItems?: number; readonly maxBytes?: number },
): ContextItem[] => {
  const maxItems = opts?.maxItems ?? DEFAULT_MAX_ITEMS
  const maxBytes = opts?.maxBytes ?? DEFAULT_MAX_BYTES
  const kept: ContextItem[] = []
  let usedBytes = 2
  for (const raw of items) {
    if (kept.length >= maxItems) {
      break
    }
    const item: ContextItem =
      raw.id !== undefined && raw.id.length > 0
        ? { id: raw.id, content: raw.content }
        : { content: raw.content }
    const encoded = utf8Bytes(JSON.stringify(item)) + (kept.length > 0 ? 1 : 0)
    if (usedBytes + encoded > maxBytes) {
      continue
    }
    usedBytes += encoded
    kept.push(item)
  }
  return kept
}

export const recallContextEffect = (
  client: AnyClient,
  params: AclpInputSubmittedParams,
  opts?: RecallContextOptions,
): Effect.Effect<ContextReply, SuperalignedError> => {
  const eff = toEffectClient(client)
  const prompt = extractPrompt(params)
  const skipFiller = opts?.skipFiller ?? true
  if (prompt.trim().length === 0 || (skipFiller && isFillerPrompt(prompt))) {
    return Effect.succeed({ context: [] })
  }
  const maxItems = opts?.maxItems ?? opts?.limit ?? DEFAULT_MAX_ITEMS
  const maxBytes = opts?.maxBytes ?? DEFAULT_MAX_BYTES
  const limit = opts?.limit ?? maxItems
  const workspace = opts?.workspace ?? extractWorkspace(params.structuredContent)
  const request: RecallRequest = {
    prompt,
    sessionKey: params.sessionId,
    limit,
    withMemories: true,
    ...(workspace === undefined ? {} : { workspace }),
  }
  const call =
    opts?.graph !== undefined
      ? eff.graphs.recall(opts.graph, request, opts.requestOptions)
      : eff.recall(request, opts?.requestOptions)
  return call.pipe(
    Effect.map((result) => {
      const rawItems: ContextItem[] =
        result.memories !== undefined
          ? result.memories.map((memory) =>
              memory.id.length > 0
                ? { id: memory.id, content: memory.content }
                : { content: memory.content },
            )
          : result.context.trim().length > 0
            ? [{ content: result.context }]
            : []
      return { context: buildContextItems(rawItems, { maxItems, maxBytes }) }
    }),
  )
}

export const recallContext = (
  client: AnyClient,
  params: AclpInputSubmittedParams,
  opts?: RecallContextOptions,
): Promise<ContextReply> =>
  runPromise(
    recallContextEffect(client, params, opts),
    opts?.requestOptions?.signal === undefined ? undefined : { signal: opts.requestOptions.signal },
  )

export const applyFactEffect = (
  client: AnyClient,
  fact: ApplyFactInput,
  opts?: RequestOptions,
): Effect.Effect<ApplyBatchResponse, SuperalignedError> => {
  const eff = toEffectClient(client)
  const writeOp: Record<string, unknown> = {
    op: 'write',
    content: fact.content,
    category: fact.category ?? 'fact',
    ...(fact.sessionKey === undefined ? {} : { session_key: fact.sessionKey }),
    ...(fact.workspace === undefined ? {} : { workspace: fact.workspace }),
    ...(fact.entityRef === undefined ? {} : { entity_ref: fact.entityRef }),
  }
  const batch: ApplyBatchRequest = {
    operations: [writeOp],
    ...(fact.idempotencyKey === undefined ? {} : { idempotency_key: fact.idempotencyKey }),
    ...(fact.sessionKey === undefined ? {} : { session_key: fact.sessionKey }),
  }
  return eff.graphs.apply(fact.graph ?? 'default', batch, opts)
}

export const applyFact = (
  client: AnyClient,
  fact: ApplyFactInput,
  opts?: RequestOptions,
): Promise<ApplyBatchResponse> =>
  runPromise(
    applyFactEffect(client, fact, opts),
    opts?.signal === undefined ? undefined : { signal: opts.signal },
  )

export const createAclpMemoryHandler = (
  client: AnyClient,
  opts?: AclpMemoryHandlerOptions,
): AclpMemoryCallbacks => {
  const onCapture = opts?.onCapture
  const onFlush = opts?.onFlush
  const failOpen = opts?.failOpen ?? false
  const onError = opts?.onError

  const callbacks: {
    'input.submitted': AclpCallback<AclpInputSubmittedParams>
    'tool.finished'?: AclpCallback<AclpToolFinishedParams>
    'model.finished'?: AclpCallback<AclpModelFinishedParams>
    'session.ended'?: AclpCallback<AclpSessionEndedParams>
    'context.compaction.requested'?: AclpCallback<AclpContextCompactionRequestedParams>
  } = {
    'input.submitted': {
      result: contextResult,
      handle: async (params, context) => {
        const prompt = extractPrompt(params)
        const workspace = opts?.workspace ?? extractWorkspace(params.structuredContent)
        if (onCapture !== undefined && prompt.trim().length > 0) {
          await onCapture(
            {
              sessionId: params.sessionId,
              role: 'user',
              content: prompt,
              event: 'input.submitted',
              ...(workspace === undefined ? {} : { workspace }),
            },
            context,
          )
        }
        try {
          return await recallContext(client, params, opts)
        } catch (error) {
          onError?.(error)
          if (failOpen) {
            return { context: [] }
          }
          throw error
        }
      },
    },
  }

  if (onCapture !== undefined) {
    callbacks['tool.finished'] = {
      handle: async (params, context) => {
        const text = summarizeToolFinished(params)
        if (text !== undefined) {
          await onCapture(
            {
              sessionId: params.sessionId,
              role: 'assistant',
              content: text,
              event: 'tool.finished',
            },
            context,
          )
        }
      },
    }
    callbacks['model.finished'] = {
      handle: async (params, context) => {
        const text = extractModelReply(params)
        if (text !== undefined) {
          await onCapture(
            {
              sessionId: params.sessionId,
              role: 'assistant',
              content: text,
              event: 'model.finished',
            },
            context,
          )
        }
      },
    }
  }

  if (onFlush !== undefined) {
    callbacks['session.ended'] = {
      handle: async (params, context) => {
        await onFlush({ sessionId: params.sessionId, reason: 'session.ended' }, context)
      },
    }
    callbacks['context.compaction.requested'] = {
      handle: async (params, context) => {
        await onFlush(
          { sessionId: params.sessionId, reason: 'context.compaction.requested' },
          context,
        )
      },
    }
  }

  return callbacks
}

export const createMemoryCallbacks = createAclpMemoryHandler
