import { Effect } from 'effect'
import type { RequestOptions, Settings } from '../config.ts'
import type { BfmError } from '../errors.ts'
import { OPERATIONS } from '../operations.ts'
import {
  RecallFeedback,
  RecallFeedbackResult,
  RecallLog,
  RecallRequest,
  RecallResult,
} from '../schemas/index.ts'
import { call, validated } from '../transport.ts'
import type { ListOptions } from './health.ts'

export interface RecallLogOptions extends ListOptions {
  readonly since?: string
  readonly until?: string
  readonly view?: string
}

export const recalls = (settings: Settings) => ({
  run: (input: RecallRequest, opts?: RequestOptions): Effect.Effect<RecallResult, BfmError> =>
    validated(RecallRequest, input, 'recall request').pipe(
      Effect.flatMap((body) =>
        call(settings, { op: OPERATIONS.recallsRun, body, response: RecallResult }, opts),
      ),
    ),
  list: (opts?: RecallLogOptions): Effect.Effect<RecallLog, BfmError> =>
    call(
      settings,
      {
        op: OPERATIONS.recallsList,
        query: {
          since: opts?.since,
          until: opts?.until,
          view: opts?.view,
          limit: opts?.limit,
          cursor: opts?.cursor,
        },
        response: RecallLog,
      },
      opts,
    ),
  feedback: (
    input: RecallFeedback,
    opts?: RequestOptions,
  ): Effect.Effect<RecallFeedbackResult, BfmError> =>
    validated(RecallFeedback, input, 'recall feedback').pipe(
      Effect.flatMap((body) =>
        call(
          settings,
          { op: OPERATIONS.recallsFeedback, body, response: RecallFeedbackResult },
          opts,
        ),
      ),
    ),
})
