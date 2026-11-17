import type { Effect } from 'effect'
import type { RequestOptions, Settings } from '../config.ts'
import type { BfmError } from '../errors.ts'
import { OPERATIONS } from '../operations.ts'
import { Health } from '../schemas/index.ts'
import { call } from '../transport.ts'

export interface ListOptions extends RequestOptions {
  readonly limit?: number
  readonly cursor?: string
}

export const health =
  (settings: Settings) =>
  (opts?: RequestOptions): Effect.Effect<Health, BfmError> =>
    call(settings, { op: OPERATIONS.health, response: Health }, opts)
