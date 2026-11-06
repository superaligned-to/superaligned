import { Effect, Either } from "effect";
import type { ApiError } from "./errors.ts";

export function runQuery<A>(effect: Effect.Effect<A, ApiError>, signal: AbortSignal): Promise<A> {
  return Effect.runPromise(Effect.either(effect), { signal }).then((result) => {
    // Throw only expected tagged failures; defects remain rejected FiberFailures.
    if (Either.isLeft(result)) {
      throw result.left;
    }

    return result.right;
  });
}
