import { Effect } from 'effect'
import type { RequestOptions, Settings } from '../config.ts'
import type { BfmError } from '../errors.ts'
import { OPERATIONS } from '../operations.ts'
import { RecallRequest, RecallResult } from '../schemas/index.ts'
import { call, validated } from '../transport.ts'

export const recalls = (settings: Settings) => ({
  run: (input: RecallRequest, opts?: RequestOptions): Effect.Effect<RecallResult, BfmError> =>
    validated(RecallRequest, input, 'recall request').pipe(
      Effect.flatMap((body) =>
        call(settings, { op: OPERATIONS.recallsRun, body, response: RecallResult }, opts),
      ),
    ),
})
