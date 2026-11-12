import { Effect } from 'effect'
import type { RequestOptions, Settings } from '../config.ts'
import type { BfmError } from '../errors.ts'
import { OPERATIONS } from '../operations.ts'
import { IngestBatch, type IngestItem, IngestResult } from '../schemas/index.ts'
import { call, validated } from '../transport.ts'

export const ingest = (settings: Settings) => ({
  send: (
    input: IngestItem | readonly IngestItem[],
    opts?: RequestOptions,
  ): Effect.Effect<IngestResult, BfmError> =>
    validated(IngestBatch, { items: Array.isArray(input) ? input : [input] }, 'ingest batch').pipe(
      Effect.flatMap((body) =>
        call(
          settings,
          { op: OPERATIONS.ingestSend, body, response: IngestResult, accept: [202, 207, 422] },
          opts,
        ),
      ),
    ),
})
