import assert from "node:assert/strict";
import { setImmediate as settle } from "node:timers/promises";
import { QueryClient } from "@tanstack/react-query";
import { Effect, Either, Schema } from "effect";
import { test } from "vitest";
import { createActor, SimulatedClock } from "xstate";
import {
  ApiDecodeError,
  ApiHttpError,
  ApiInputError,
  ApiJsonError,
  ApiTransportError,
  apiErrorMessage,
  isApiError,
} from "../../api/errors.ts";
import { GraphPayload } from "../../graph/index.ts";
import type { RecallLogEntry } from "./api.ts";
import { compareEntries, createGraphApi, recallLogId } from "./api.ts";
import { liveMachine } from "./live-machine.ts";
import { createGraphQueries, graphQueryOptions } from "./queries.ts";

const graph = { namespace: "main", version: "v1", nodes: [{ id: "m1", kind: "memory", importance: 0.7 }], edges: [] };

const recall = {
  context: "remember",
  includedMemories: [{ id: "m1", locator: "main/m1.md" }],
  truncated: false,
  degraded: false,
  seedCount: 1,
  expandedCount: 0,
};

const entry: RecallLogEntry = {
  at: "2026-11-06T12:00:00.000Z",
  seq: 1,
  tokenId: "local",
  namespace: "main",
  seeds: [{ id: "m1", score: 0.8 }],
  selectedIds: ["m1"],
  packedTokens: 5,
  truncated: false,
  latencyMs: 2,
};

const slice = { namespace: "main", items: [entry], nextCursor: null, limit: 1, clamped: false };

function client(): QueryClient {
  return new QueryClient({ defaultOptions: { queries: { retry: false, gcTime: 0 } } });
}

function deferred<T>() {
  let complete: ((value: T) => void) | undefined;
  const promise = new Promise<T>((resolve) => {
    complete = resolve;
  });

  return {
    promise,

    resolve(value: T) {
      assert.ok(complete);

      complete(value);
    },
  };
}

test("graph schema preserves graph fields but drops removed hosted fields", () => {
  const value = Schema.decodeUnknownSync(GraphPayload)({
    ...graph,
    namespaces: ["private", "main"],
    earliest: "2026-01-01",
    asOf: "2026-02-01",
    nodes: [{ ...graph.nodes[0], namespace: "private", agent: "machine/agent", tags: ["import"], threadId: "thread" }],
  });

  assert.equal("namespaces" in value, false);
  assert.equal("namespace" in (value.nodes[0] ?? {}), false);
  assert.equal("agent" in (value.nodes[0] ?? {}), false);
  assert.deepEqual(value.nodes[0]?.tags, ["import"]);

  value.nodes.push({ id: "e1", kind: "entity", subtype: "person", importance: 1 });

  assert.equal(value.nodes.length, 2);
  assert.equal(
    Either.isLeft(
      Schema.decodeUnknownEither(GraphPayload)({ ...graph, nodes: [{ id: "m1", kind: "unknown", importance: 1 }] }),
    ),
    true,
  );
});

test("API serializes validated recall input and decodes result", async () => {
  const requests: {
    url: string;
    init: RequestInit | undefined;
  }[] = [];
  const api = createGraphApi(async (url, init) => {
    requests.push({ url: String(url), init });

    return Response.json(recall);
  });

  const result = await Effect.runPromise(
    api.recall({ prompt: "why?", namespace: "main", sessionKey: "ui:one", trace: true }),
  );

  assert.equal(result.includedMemories[0]?.id, "m1");
  assert.equal(requests[0]?.url, "/v1/recalls?namespace=main");
  assert.equal(requests[0]?.init?.method, "POST");
  assert.deepEqual(JSON.parse(String(requests[0]?.init?.body)), {
    prompt: "why?",
    sessionKey: "ui:one",
    trace: true,
  });
  assert.ok(requests[0]?.init?.signal instanceof AbortSignal);
});

test("invalid recall input and recallLog query never reach fetch", async () => {
  let calls = 0;
  const api = createGraphApi(async () => {
    calls += 1;

    return Response.json(recall);
  });

  const invalidRecall = await Effect.runPromise(
    Effect.either(api.recall({ prompt: "   ", namespace: "main", sessionKey: "ui", trace: true })),
  );
  const invalidRecallLog = await Effect.runPromise(Effect.either(api.recallLog("main", { limit: 0 })));

  assert.ok(Either.isLeft(invalidRecall) && invalidRecall.left instanceof ApiInputError);
  assert.ok(Either.isLeft(invalidRecallLog) && invalidRecallLog.left instanceof ApiInputError);
  assert.equal(calls, 0);
});

test("recallLog requests encode namespace and cursor without since filters", async () => {
  const urls: string[] = [];
  const api = createGraphApi(async (url) => {
    urls.push(String(url));

    return Response.json(slice);
  });

  await Effect.runPromise(api.recallLog("team / main", { limit: 1 }));
  await Effect.runPromise(api.recallLog("team / main", { cursor: "before+one/=", limit: 10 }));

  const head = new URL(urls[0] ?? "", "https://memory.test");
  const next = new URL(urls[1] ?? "", "https://memory.test");

  assert.equal(head.searchParams.get("namespace"), "team / main");
  assert.equal(head.searchParams.get("limit"), "1");
  assert.equal(head.searchParams.has("since"), false);
  assert.equal(head.searchParams.has("cursor"), false);
  assert.equal(next.searchParams.get("cursor"), "before+one/=");
  assert.equal(next.searchParams.get("limit"), "10");
});

test("HTTP failures keep decoded server message, status and request correlation", async () => {
  const api = createGraphApi(async () =>
    Response.json(
      { error: { code: "invalid_request", message: "the graph is not wired" } },
      { status: 400, headers: { "x-request-id": "request-1" } },
    ),
  );

  const result = await Effect.runPromise(Effect.either(api.graph()));

  assert.ok(Either.isLeft(result));
  assert.ok(result.left instanceof ApiHttpError);
  assert.equal(result.left.status, 400);
  assert.equal(result.left.correlationId, "request-1");
  assert.match(apiErrorMessage(result.left), /the graph is not wired/);
  assert.equal(isApiError(result.left), true);
});

test("invalid JSON differs from valid JSON with the wrong response shape", async () => {
  const badJson = createGraphApi(async () => new Response("not json", { status: 200 }));
  const badShape = createGraphApi(async () =>
    Response.json({ ...graph, edges: [{ from: "m1", to: "e1", kind: "mentions", weight: "heavy", confidence: 1 }] }),
  );

  const invalidJson = await Effect.runPromise(Effect.either(badJson.graph()));
  const invalidShape = await Effect.runPromise(Effect.either(badShape.graph()));

  assert.ok(Either.isLeft(invalidJson) && invalidJson.left instanceof ApiJsonError);
  assert.ok(Either.isLeft(invalidShape) && invalidShape.left instanceof ApiDecodeError);
});

test("recall traces and recallLog entries reject malformed nested wire fields", async () => {
  const badRecall = createGraphApi(async () =>
    Response.json({ ...recall, trace: { walk: [{ id: "m1", score: "high", hops: 0 }], selected: [] } }),
  );
  const badRecallLog = createGraphApi(async () =>
    Response.json({ ...slice, items: [{ ...entry, selectedIds: [42] }] }),
  );

  const recallResult = await Effect.runPromise(
    Effect.either(badRecall.recall({ prompt: "why", namespace: "main", sessionKey: "ui", trace: true })),
  );
  const recallLogResult = await Effect.runPromise(Effect.either(badRecallLog.recallLog("main", { limit: 1 })));

  assert.ok(Either.isLeft(recallResult) && recallResult.left instanceof ApiDecodeError);
  assert.ok(Either.isLeft(recallLogResult) && recallLogResult.left instanceof ApiDecodeError);
});

test("unsafe HTTP bodies never appear as invented server messages", async () => {
  const api = createGraphApi(
    async () => new Response("<html>proxy error</html>", { status: 503, statusText: "Service Unavailable" }),
  );

  const result = await Effect.runPromise(Effect.either(api.graph()));

  assert.ok(Either.isLeft(result) && result.left instanceof ApiHttpError);
  assert.match(apiErrorMessage(result.left), /503: Service Unavailable/);
  assert.doesNotMatch(apiErrorMessage(result.left), /<html>/);
});

test("error presentation unwraps expected failures from the Effect runtime", async () => {
  const api = createGraphApi(async () =>
    Response.json({ error: { code: "invalid_request", message: "graph disabled" } }, { status: 400 }),
  );

  await assert.rejects(Effect.runPromise(api.graph()), (error: unknown) => {
    assert.match(apiErrorMessage(error), /graph disabled/);

    return true;
  });
});

test("network failures are tagged without losing their cause", async () => {
  const cause = new TypeError("network offline");
  const api = createGraphApi(async () => {
    throw cause;
  });

  const result = await Effect.runPromise(Effect.either(api.graph("main")));

  assert.ok(Either.isLeft(result) && result.left instanceof ApiTransportError);
  assert.equal(result.left.cause, cause);
});

test("Query deduplicates graph requests and refresh invalidates the exact cache", async () => {
  const pending = deferred<Response>();
  let calls = 0;
  const api = createGraphApi(async () => {
    calls += 1;

    return calls === 1 ? pending.promise : Response.json({ ...graph, version: "v2" });
  });
  const queryClient = client();

  try {
    const first = queryClient.fetchQuery(graphQueryOptions(api, "main"));
    const second = queryClient.fetchQuery(graphQueryOptions(api, "main"));

    pending.resolve(Response.json(graph));

    assert.equal((await first).version, "v1");
    assert.equal((await second).version, "v1");
    assert.equal(calls, 1);

    const adapters = createGraphQueries(api, queryClient);

    assert.equal((await adapters.refreshGraph("main", new AbortController().signal)).version, "v2");
    assert.equal(
      queryClient.getQueryData(["memory-graph", "main"]),
      await queryClient.fetchQuery(graphQueryOptions(api, "main")),
    );
    assert.equal(calls, 2);
  } finally {
    queryClient.clear();
  }
});

test("Query retains tagged protocol failures for workflow error handling", async () => {
  const api = createGraphApi(async () => new Response("bad", { status: 502 }));
  const queryClient = client();

  try {
    await assert.rejects(
      queryClient.fetchQuery(graphQueryOptions(api)),
      (error: unknown) => error instanceof ApiHttpError && error.status === 502,
    );
  } finally {
    queryClient.clear();
  }
});

test("cancelling one recallLog consumer leaves the shared Query request alive", async () => {
  const started = deferred<AbortSignal>();
  const pending = deferred<Response>();
  const api = createGraphApi(async (_url, init) => {
    assert.ok(init?.signal);
    started.resolve(init.signal);
    return pending.promise;
  });
  const queryClient = client();

  try {
    const controller = new AbortController();
    const adapters = createGraphQueries(api, queryClient);
    const read = adapters.readRecallLog("main", { limit: 1 }, controller.signal);
    const joined = adapters.readRecallLog("main", { limit: 1 }, new AbortController().signal);
    const rejected = assert.rejects(read, (error: unknown) => isApiError(error) && error._tag === "ApiAborted");

    const fetchSignal = await started.promise;

    controller.abort();
    await rejected;
    assert.equal(fetchSignal.aborted, false);

    pending.resolve(Response.json(slice));
    assert.deepEqual(await joined, slice);

    assert.deepEqual(queryClient.getQueryData(["recall-log", "main", null, 1]), slice);
  } finally {
    queryClient.clear();
  }
});

test("already cancelled graph consumers do not start network work", async () => {
  let calls = 0;
  const api = createGraphApi(async () => {
    calls += 1;

    return Response.json(graph);
  });
  const queryClient = client();

  try {
    const controller = new AbortController();
    controller.abort();

    await assert.rejects(createGraphQueries(api, queryClient).refreshGraph("main", controller.signal));
    assert.equal(calls, 0);
  } finally {
    queryClient.clear();
  }
});

test("cancelled graph consumers cannot receive late responses but Query can cache them", async () => {
  const started = deferred<AbortSignal>();
  const pending = deferred<Response>();
  const api = createGraphApi(async (_url, init) => {
    assert.ok(init?.signal);
    started.resolve(init.signal);
    return pending.promise;
  });
  const queryClient = client();

  try {
    queryClient.setQueryData(["memory-graph", "main"], graph);

    const controller = new AbortController();
    const adapters = createGraphQueries(api, queryClient);
    const refresh = adapters.refreshGraph("main", controller.signal);
    const joined = adapters.refreshGraph("main", new AbortController().signal);
    const rejected = assert.rejects(refresh, (error: unknown) => isApiError(error) && error._tag === "ApiAborted");

    const fetchSignal = await started.promise;

    controller.abort();
    await rejected;
    assert.equal(fetchSignal.aborted, false);

    pending.resolve(Response.json({ ...graph, version: "v2" }));
    assert.equal((await joined).version, "v2");

    assert.deepEqual(queryClient.getQueryData(["memory-graph", "main"]), { ...graph, version: "v2" });
  } finally {
    queryClient.clear();
  }
});

test("cancelling manual graph refresh does not cancel shared live playback", async () => {
  const started = deferred<AbortSignal>();
  const pending = deferred<Response>();
  const playing = deferred<void>();
  const played = deferred<GraphPayload>();
  const clock = new SimulatedClock();
  let graphReads = 0;
  let recallLogReads = 0;
  const api = createGraphApi(async (url, init) => {
    if (String(url).startsWith("/v1/graph")) {
      assert.ok(init?.signal);
      graphReads += 1;
      started.resolve(init.signal);

      return pending.promise;
    }

    recallLogReads += 1;

    return Response.json({ ...slice, items: [{ ...entry, seq: Math.min(recallLogReads, 2) }] });
  });
  const queryClient = client();
  const adapters = createGraphQueries(api, queryClient);
  const actor = createActor(liveMachine, {
    clock,
    input: {
      namespace: "main",
      sessionKey: "manual-session",
      pollMs: 10,
      playMs: 20,
      readRecallLog: adapters.readRecallLog,
      async play(_entry, signal) {
        playing.resolve();
        played.resolve(await adapters.refreshGraph("main", signal));
      },
    },
  }).start();

  try {
    await settle();
    clock.increment(10);
    await settle();

    const manual = new AbortController();
    const refresh = adapters.refreshGraph("main", manual.signal);
    const rejected = assert.rejects(refresh, (error: unknown) => isApiError(error) && error._tag === "ApiAborted");
    const fetchSignal = await started.promise;

    clock.increment(10);
    await playing.promise;
    await settle();
    manual.abort();
    await rejected;

    assert.equal(fetchSignal.aborted, false);
    pending.resolve(Response.json({ ...graph, version: "shared-live" }));

    assert.equal((await played.promise).version, "shared-live");
    await settle();

    assert.equal(graphReads, 1);
    assert.equal(actor.getSnapshot().status, "active");
    assert.equal(actor.getSnapshot().context.error, null);
    assert.equal(actor.getSnapshot().context.history[0]?.seq, 2);
  } finally {
    actor.stop();
    queryClient.clear();
  }
});

test("Query-owner recallLog cancellation becomes an expected failure and live polling recovers", async () => {
  const started = deferred<AbortSignal>();
  const pending = deferred<Response>();
  const clock = new SimulatedClock();
  let reads = 0;
  const api = createGraphApi(async (_url, init) => {
    reads += 1;

    if (reads === 1) {
      assert.ok(init?.signal);
      started.resolve(init.signal);

      return pending.promise;
    }

    return Response.json(slice);
  });
  const queryClient = client();
  const adapters = createGraphQueries(api, queryClient);
  const actor = createActor(liveMachine, {
    clock,
    input: {
      namespace: "main",
      sessionKey: "manual-session",
      pollMs: 10,
      readRecallLog: adapters.readRecallLog,
      play: async () => undefined,
    },
  }).start();

  try {
    const fetchSignal = await started.promise;
    const joined = adapters.readRecallLog("main", { limit: 1 }, new AbortController().signal);
    const rejected = assert.rejects(joined, (error: unknown) => isApiError(error) && error._tag === "ApiAborted");

    await queryClient.cancelQueries({ queryKey: ["recall-log", "main", null, 1], exact: true });
    await rejected;
    await settle();

    assert.equal(fetchSignal.aborted, true);
    assert.equal(actor.getSnapshot().status, "active");
    assert.match(actor.getSnapshot().context.error ?? "", /cancelled/);

    pending.resolve(Response.json(slice));
    clock.increment(10);
    await settle();

    assert.equal(reads, 2);
    assert.equal(actor.getSnapshot().status, "active");
    assert.equal(actor.getSnapshot().context.error, null);
  } finally {
    actor.stop();
    queryClient.clear();
  }
});

test("recallLog identity and ordering retain local-token entries", () => {
  const later = { ...entry, seq: 2, sessionKey: "another-ui" };

  assert.notEqual(recallLogId(entry), recallLogId(later));
  assert.ok(compareEntries(entry, later) < 0);
  assert.ok(compareEntries(later, entry) > 0);
  assert.equal(compareEntries(entry, entry), 0);
});
