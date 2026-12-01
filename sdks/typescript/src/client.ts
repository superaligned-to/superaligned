import { Effect } from 'effect'
import { type SuperalignedOptions, settingsOf } from './config.ts'
import type { ConfigError } from './errors.ts'
import { graphs } from './groups/graphs.ts'
import { health } from './groups/health.ts'
import { recalls } from './groups/recalls.ts'

export interface SuperalignedClient {
  readonly health: ReturnType<typeof health>
  readonly recalls: ReturnType<typeof recalls>
  readonly graphs: ReturnType<typeof graphs>
}

export type BfmClient = SuperalignedClient

export const makeSuperalignedClient = (
  opts: SuperalignedOptions,
): Effect.Effect<SuperalignedClient, ConfigError> =>
  settingsOf(opts).pipe(
    Effect.map((settings) => ({
      health: health(settings),
      recalls: recalls(settings),
      graphs: graphs(settings),
    })),
  )

export const makeBfmClient = makeSuperalignedClient
