import type { Effect } from 'effect'
import type { RequestOptions, Settings } from '../config.ts'
import type { BfmError } from '../errors.ts'
import { OPERATIONS } from '../operations.ts'
import { Health, StringPage } from '../schemas/index.ts'
import { call } from '../transport.ts'

export interface ListOptions extends RequestOptions {
  readonly limit?: number
  readonly cursor?: string
}

export const health =
  (settings: Settings) =>
  (opts?: RequestOptions): Effect.Effect<Health, BfmError> =>
    call(settings, { op: OPERATIONS.health, response: Health }, opts)

export const namespaces = (settings: Settings) => ({
  list: (opts?: ListOptions): Effect.Effect<StringPage, BfmError> =>
    call(
      settings,
      {
        op: OPERATIONS.namespacesList,
        query: { limit: opts?.limit, cursor: opts?.cursor },
        response: StringPage,
      },
      opts,
    ),
})
