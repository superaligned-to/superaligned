import { Effect } from 'effect'
import { type BfmOptions, settingsOf } from './config.ts'
import type { ConfigError } from './errors.ts'
import { graphs } from './groups/graphs.ts'
import { health } from './groups/health.ts'
import { recalls } from './groups/recalls.ts'

export interface BfmClient {
  readonly health: ReturnType<typeof health>
  readonly recalls: ReturnType<typeof recalls>
  readonly graphs: ReturnType<typeof graphs>
}

export const makeBfmClient = (opts: BfmOptions): Effect.Effect<BfmClient, ConfigError> =>
  settingsOf(opts).pipe(
    Effect.map((settings) => ({
      health: health(settings),
      recalls: recalls(settings),
      graphs: graphs(settings),
    })),
  )
