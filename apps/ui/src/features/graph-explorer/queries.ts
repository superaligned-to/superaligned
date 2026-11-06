import type { QueryClient } from "@tanstack/react-query";
import { isCancelledError, queryOptions } from "@tanstack/react-query";
import { Effect, Either } from "effect";
import type { ApiError, GraphApi, GraphPayload, JournalQuery, RecallJournalSlice } from "./api.ts";
import { ApiAborted } from "./api.ts";

const GRAPH_CACHE_MS = 5 * 60 * 1000;

const JOURNAL_CACHE_MS = 30 * 1000;

function runQuery<A>(effect: Effect.Effect<A, ApiError>, signal: AbortSignal): Promise<A> {
  return Effect.runPromise(Effect.either(effect), { signal }).then((result) => {
    // Throw only expected tagged failures; defects remain rejected FiberFailures.
    if (Either.isLeft(result)) {
      throw result.left;
    }

    return result.right;
  });
}

export function graphQueryOptions(api: GraphApi, namespace?: string) {
  return queryOptions({
    queryKey: ["memory-graph", namespace ?? null] as const,
    queryFn: ({ signal }) => runQuery(api.graph(namespace), signal),
    staleTime: Infinity,
    gcTime: GRAPH_CACHE_MS,
    retry: false,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  });
}

function journalQueryOptions(api: GraphApi, namespace: string, query: JournalQuery) {
  return queryOptions({
    queryKey: ["recall-journal", namespace, query.cursor ?? null, query.limit] as const,
    queryFn: ({ signal }) => runQuery(api.journal(namespace, query), signal),
    staleTime: 0,
    gcTime: JOURNAL_CACHE_MS,
    retry: false,
    refetchOnWindowFocus: false,
    refetchOnReconnect: false,
  });
}

function consumeQuery<A>(signal: AbortSignal, read: () => Promise<A>): Promise<A> {
  const cancelled = () => new ApiAborted({ message: "The graph workflow request was cancelled" });

  if (signal.aborted) {
    return Promise.reject(cancelled());
  }

  // ES2022 is the application's compiler/runtime baseline; withResolvers needs ES2024.
  return new Promise<A>((resolve, reject) => {
    const onAbort = () => {
      signal.removeEventListener("abort", onAbort);
      reject(cancelled());
    };

    signal.addEventListener("abort", onAbort, { once: true });

    read().then(
      (value) => {
        signal.removeEventListener("abort", onAbort);

        if (signal.aborted) {
          reject(cancelled());
        } else {
          resolve(value);
        }
      },
      (error: unknown) => {
        signal.removeEventListener("abort", onAbort);

        reject(signal.aborted || isCancelledError(error) ? cancelled() : error);
      },
    );
  });
}

export interface GraphQueries {
  refreshGraph(namespace: string | undefined, signal: AbortSignal): Promise<GraphPayload>;

  readJournal(namespace: string, query: JournalQuery, signal: AbortSignal): Promise<RecallJournalSlice>;
}

export function createGraphQueries(api: GraphApi, queryClient: QueryClient): GraphQueries {
  return {
    refreshGraph: (namespace, signal) => {
      const options = graphQueryOptions(api, namespace);

      return consumeQuery(signal, async () => {
        await queryClient.invalidateQueries({ queryKey: options.queryKey, exact: true, refetchType: "none" });

        if (signal.aborted) {
          throw new ApiAborted({ message: "The graph refresh was cancelled" });
        }

        return queryClient.fetchQuery(options);
      });
    },

    readJournal: (namespace, query, signal) => {
      const options = journalQueryOptions(api, namespace, query);

      return consumeQuery(signal, () => queryClient.fetchQuery(options));
    },
  };
}
