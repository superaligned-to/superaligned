import { Effect } from 'effect'
import { type BfmOptions, settingsOf } from './config.ts'
import type { ConfigError } from './errors.ts'
import { graphs } from './groups/graphs.ts'
import { health } from './groups/health.ts'
import { ingest } from './groups/ingest.ts'
import { memories } from './groups/memories.ts'
import { recalls } from './groups/recalls.ts'
import { turns } from './groups/turns.ts'

export interface BfmClient {
  readonly health: ReturnType<typeof health>
  readonly memories: ReturnType<typeof memories>
  readonly recalls: ReturnType<typeof recalls>
  readonly turns: ReturnType<typeof turns>
  readonly ingest: ReturnType<typeof ingest>
  readonly graphs: ReturnType<typeof graphs>
}

export const makeBfmClient = (opts: BfmOptions): Effect.Effect<BfmClient, ConfigError> =>
  settingsOf(opts).pipe(
    Effect.map((settings) => ({
      health: health(settings),
      memories: memories(settings),
      recalls: recalls(settings),
      turns: turns(settings),
      ingest: ingest(settings),
      graphs: graphs(settings),
    })),
  )
