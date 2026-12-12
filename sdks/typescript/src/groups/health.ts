import type { Effect } from 'effect'
import type { RequestOptions, Settings } from '../config.ts'
import type { SuperalignedError } from '../errors.ts'
import { OPERATIONS } from '../operations.ts'
import { Health } from '../schemas/index.ts'
import { call } from '../transport.ts'

export const health =
  (settings: Settings) =>
  (opts?: RequestOptions): Effect.Effect<Health, SuperalignedError> =>
    call(settings, { op: OPERATIONS.health, response: Health }, opts)
