import { Effect } from 'effect'
import type { RequestOptions, Settings } from '../config.ts'
import type { BfmError } from '../errors.ts'
import { OPERATIONS } from '../operations.ts'
import { TurnRequest, TurnResult } from '../schemas/index.ts'
import { call, validated } from '../transport.ts'

export const turns = (settings: Settings) => ({
  send: (input: TurnRequest, opts?: RequestOptions): Effect.Effect<TurnResult, BfmError> =>
    validated(TurnRequest, input, 'turn').pipe(
      Effect.flatMap((body) =>
        call(settings, { op: OPERATIONS.turnsSend, body, response: TurnResult }, opts),
      ),
    ),
})
