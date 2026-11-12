import { Cause, Effect, Exit } from 'effect'

export const runPromise = async <A, E>(
  effect: Effect.Effect<A, E>,
  opts?: { readonly signal?: AbortSignal },
): Promise<A> => {
  const exit = await Effect.runPromiseExit(effect, opts)
  if (Exit.isSuccess(exit)) {
    return exit.value
  }
  throw Cause.squash(exit.cause)
}
