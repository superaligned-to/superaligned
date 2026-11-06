import { queryOptions } from "@tanstack/react-query";
import type { Effect } from "effect";
import type { ApiError } from "./errors.ts";
import { runQuery } from "./run-query.ts";

const FRESH_MS = 60_000;

export function readOptions<A>(key: readonly unknown[], read: () => Effect.Effect<A, ApiError>) {
  return queryOptions({
    queryKey: key,
    queryFn: ({ signal }) => runQuery(read(), signal),
    staleTime: FRESH_MS,
    retry: false,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  });
}
