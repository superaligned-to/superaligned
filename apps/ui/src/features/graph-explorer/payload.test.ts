import { QueryClient } from "@tanstack/react-query";
import { expect, test } from "vitest";
import type { GraphPayload } from "../../graph/index.ts";
import { createGraphApi } from "./api.ts";
import { createGraphQueries, graphQueryOptions } from "./queries.ts";
import { createGraphSynchronizer } from "./stage.tsx";

// service/graph.rs copies these optional frontmatter values without converting
// their JSON types; frontmatter.rs explicitly preserves a null supersededBy.
const metadataCases = [
  { name: "nullable metadata", supersededBy: null, threadId: null, documentRef: null },
  { name: "opaque JSON metadata", supersededBy: { source: "import" }, threadId: 42, documentRef: ["document", false] },
];

test.each(metadataCases)(
  "a supported graph with $name reaches the scene and retains searchable memories",
  async (metadata) => {
    const wire = {
      namespace: "main",
      version: "v1",
      nodes: [
        {
          id: "memory-1",
          kind: "memory",
          importance: 0.7,
          category: "fact",
          created: "2026-11-06T12:00:00Z",
          content: "PostgreSQL is the primary datastore.",
          supersededBy: metadata.supersededBy,
          threadId: metadata.threadId,
          documentRef: metadata.documentRef,
          tags: ["imported", null, 7, { label: "source" }],
        },
        { id: "entity:postgresql", kind: "entity", importance: 1 },
      ],
      edges: [{ from: "memory-1", to: "entity:postgresql", kind: "mentions", weight: 1, confidence: 1 }],
    };

    const client = new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } });

    const api = createGraphApi(async () => Response.json(wire));

    const queries = createGraphQueries(api, client);

    const options = graphQueryOptions(api);

    const loads: GraphPayload[] = [];

    const synchronize = createGraphSynchronizer(() => client.getQueryData<GraphPayload>(options.queryKey));

    try {
      await queries.refreshGraph(undefined, new AbortController().signal);
      synchronize(
        {
          load: (graph): void => {
            loads.push(graph);
          },
        },
        { namespace: "main", version: "before", nodes: [], edges: [] },
      );

      const loaded = loads[0];

      expect(
        loaded?.nodes.filter((node) => node.content?.toLocaleLowerCase().includes("datastore")).map((node) => node.id),
      ).toEqual(["memory-1"]);
      expect(loaded?.edges[0]).toEqual({
        from: "memory-1",
        to: "entity:postgresql",
        kind: "mentions",
        weight: 1,
        confidence: 1,
      });
      expect(loaded?.nodes[0]?.supersededBy).toEqual(metadata.supersededBy);
      expect(loaded?.nodes[0]?.threadId).toEqual(metadata.threadId);
      expect(loaded?.nodes[0]?.documentRef).toEqual(metadata.documentRef);
      expect(loaded?.nodes[0]?.tags).toEqual(["imported", null, 7, { label: "source" }]);
    } finally {
      client.clear();
    }
  },
);
