import type { QueryClient } from "@tanstack/react-query";
import { isCancelledError, queryOptions } from "@tanstack/react-query";
import { ApiAborted } from "../../api/errors.ts";
import { runQuery } from "../../api/run-query.ts";
import type { GraphApi, GraphPayload, RecallLogQuery, RecallLogSlice } from "./api.ts";

const GRAPH_CACHE_MS = 5 * 60 * 1000;

const RECALL_LOG_CACHE_MS = 30 * 1000;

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

function recallLogQueryOptions(api: GraphApi, namespace: string, query: RecallLogQuery) {
  return queryOptions({
    queryKey: ["recall-log", namespace, query.cursor ?? null, query.limit] as const,
    queryFn: ({ signal }) => runQuery(api.recallLog(namespace, query), signal),
    staleTime: 0,
    gcTime: RECALL_LOG_CACHE_MS,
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

  readRecallLog(namespace: string, query: RecallLogQuery, signal: AbortSignal): Promise<RecallLogSlice>;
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

    readRecallLog: (namespace, query, signal) => {
      const options = recallLogQueryOptions(api, namespace, query);

      return consumeQuery(signal, () => queryClient.fetchQuery(options));
    },
  };
}
