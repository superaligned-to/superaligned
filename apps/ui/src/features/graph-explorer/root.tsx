import { useQuery, useQueryClient } from "@tanstack/react-query";
import type { ReactNode } from "react";
import { useEffect, useMemo, useState } from "react";
import { ApiAborted, apiErrorMessage, isApiError } from "../../api/errors.ts";
import { Button } from "../../controls/button.tsx";
import type { GraphPayload } from "../../graph/index.ts";
import type { GraphApi } from "./api.ts";
import { createGraphApi } from "./api.ts";
import { ExplorerPage } from "./page.tsx";
import type { GraphQueries } from "./queries.ts";
import { createGraphQueries, graphQueryOptions } from "./queries.ts";

export function GraphExplorer(): ReactNode {
  const queryClient = useQueryClient();

  const [sessionKey] = useState(() => `memory-ui:${crypto.randomUUID()}`);

  const services = useMemo(() => {
    const api = createGraphApi(globalThis.fetch.bind(globalThis));

    const queries = createGraphQueries(api, queryClient);

    const options = graphQueryOptions(api);

    return {
      api,
      queries,
      sessionKey,
      currentGraph: (): GraphPayload | undefined => queryClient.getQueryData<GraphPayload>(options.queryKey),
      cancelLiveRequests: (namespace: string): Promise<void> =>
        queryClient.cancelQueries({ queryKey: ["recall-journal", namespace] }),
      ensureNodes: async (ids: readonly string[], namespace: string, signal: AbortSignal): Promise<void> => {
        let graph = queryClient.getQueryData<GraphPayload>(options.queryKey);
        const known = new Set(graph?.nodes.map((node) => node.id));

        if (ids.some((id) => !known.has(id))) {
          graph = await queries.refreshGraph(undefined, signal);
        }

        if (signal.aborted || graph?.namespace !== namespace) {
          throw new ApiAborted({ message: "The graph selection is no longer current" });
        }
      },
    };
  }, [queryClient, sessionKey]);

  const graph = useQuery(graphQueryOptions(services.api));

  useEffect(() => {
    const hide = (): void => {
      if (document.hidden) {
        void queryClient.cancelQueries({ queryKey: ["memory-graph"] });
        void queryClient.cancelQueries({ queryKey: ["recall-journal"] });
      } else if (!queryClient.getQueryData(graphQueryOptions(services.api).queryKey)) {
        void queryClient.refetchQueries({ queryKey: ["memory-graph"], type: "active" }, { cancelRefetch: false });
      }
    };

    document.addEventListener("visibilitychange", hide);
    hide();

    return () => {
      document.removeEventListener("visibilitychange", hide);
      void queryClient.cancelQueries({ queryKey: ["memory-graph"] });
      void queryClient.cancelQueries({ queryKey: ["recall-journal"] });
    };
  }, [queryClient, services]);

  if (graph.error && !isApiError(graph.error)) {
    throw graph.error;
  }

  const notice = graph.error ? (
    <div className="graph-notice graph-panel error-notice" role="alert">
      <p>{apiErrorMessage(graph.error)}</p>
      <Button size="sm" onClick={() => void graph.refetch()}>
        Retry graph
      </Button>
    </div>
  ) : graph.isPending ? (
    <div className="graph-notice graph-panel" role="status">
      Loading memory graph…
    </div>
  ) : null;

  return graph.data ? (
    <ExplorerPage key={graph.data.namespace} payload={graph.data} services={services} notice={notice} />
  ) : (
    <main className="memory-app">{notice}</main>
  );
}

export type ExplorerServices = {
  sessionKey: string;
  ensureNodes: (ids: readonly string[], namespace: string, signal: AbortSignal) => Promise<void>;
  currentGraph: () => GraphPayload | undefined;
  cancelLiveRequests: (namespace: string) => Promise<void>;
  api: GraphApi;
  queries: GraphQueries;
};
