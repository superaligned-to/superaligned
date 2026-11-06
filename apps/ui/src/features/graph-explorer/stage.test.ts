import { expect, test } from "vitest";
import type { GraphPayload } from "../../graph/index.ts";
import { createGraphSynchronizer } from "./stage.tsx";

const initial: GraphPayload = { namespace: "default", version: "initial", nodes: [], edges: [] };

const refreshed: GraphPayload = {
  namespace: "default",
  version: "refreshed",
  nodes: [{ id: "new", kind: "memory", importance: 1 }],
  edges: [],
};

test("focus synchronization reads the committed Query cache before delayed React observer props", () => {
  const loads: GraphPayload[] = [];

  const scene = {
    load: (graph: GraphPayload): void => {
      loads.push(graph);
    },
  };

  const synchronize = createGraphSynchronizer(() => refreshed);

  synchronize(scene, initial);
  expect(loads).toEqual([refreshed]);
  expect(loads[0]?.nodes[0]?.id).toBe("new");
});

test("presentation rerenders and later Query notification do not reload the same graph", () => {
  const loads: GraphPayload[] = [];

  const scene = {
    load: (graph: GraphPayload): void => {
      loads.push(graph);
    },
  };

  const synchronize = createGraphSynchronizer(() => refreshed);

  synchronize(scene, initial);
  synchronize(scene, initial);
  synchronize(scene, refreshed);
  expect(loads).toEqual([refreshed]);
});

test("new data and a replaced canvas each receive exactly one load", () => {
  const loads: GraphPayload[] = [];

  let cached = initial;

  const scene = {
    load: (graph: GraphPayload): void => {
      loads.push(graph);
    },
  };

  const synchronize = createGraphSynchronizer(() => cached);

  synchronize(scene, initial);
  cached = refreshed;
  synchronize(scene, initial);
  synchronize(scene, refreshed);
  synchronize(
    {
      load: (graph): void => {
        loads.push(graph);
      },
    },
    refreshed,
  );
  expect(loads).toEqual([initial, refreshed, refreshed]);
});
