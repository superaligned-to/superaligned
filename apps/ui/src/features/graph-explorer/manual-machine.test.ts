import assert from "node:assert/strict";
import { Effect } from "effect";
import { test } from "vitest";
import { createActor, waitFor } from "xstate";
import { ApiHttpError } from "../../api/errors.ts";
import type { RecallResult } from "./api.ts";
import { manualMachine } from "./manual-machine.ts";

const result: RecallResult = {
  context: "actual context",
  includedMemories: [{ id: "final" }],
  truncated: false,
  degraded: false,
  seedCount: 1,
  expandedCount: 1,
  trace: {
    merged: [{ id: "root", score: 1 }],
    walk: [{ id: "walk", score: 1, hops: 1, from: "root" }],
    selected: [{ id: "prepack", score: 1 }],
  },
};

const base = {
  namespace: "default",
  sessionKey: "memory-ui:test",
  now: () => 10,
  recall: () => Effect.succeed(result),
  ensureNodes: async () => {},
  manualColor: "blue",
  liveColor: "green",
};

test("a newer selection cancels a manual focus waiting for unknown graph nodes", async () => {
  const { promise: refresh, resolve: release } = Promise.withResolvers<void>();
  let refreshSignal: AbortSignal | undefined;
  const actor = createActor(manualMachine, {
    input: {
      ...base,
      ensureNodes: (_ids, _namespace, signal) => {
        refreshSignal = signal;

        return refresh;
      },
    },
  }).start();

  actor.send({ type: "SUBMIT", prompt: "remember" });
  await waitFor(actor, (snapshot) => snapshot.matches("RESOLVING_GRAPH"));
  actor.send({ type: "SELECT", target: { kind: "node", id: "newer" } });

  assert.equal(refreshSignal?.aborted, true);

  release();
  await refresh;
  await Promise.resolve();

  assert.deepEqual(actor.getSnapshot().context.selected, { kind: "node", id: "newer" });
  assert.deepEqual(actor.getSnapshot().context.focus?.ids, ["newer"]);
  assert.equal(actor.getSnapshot().context.trails.length, 0);

  actor.stop();
});

test("manual trails use returned context packing and real traversal parent hops", async () => {
  const actor = createActor(manualMachine, { input: base }).start();

  actor.send({ type: "SUBMIT", prompt: "remember" });
  await waitFor(actor, (snapshot) => snapshot.matches("COMPLETE"));

  const trail = actor.getSnapshot().context.trails[0];

  assert.deepEqual(trail?.sel, ["final"]);
  assert.deepEqual(trail?.steps, [
    { id: "root", from: null, hop: 0 },
    { id: "walk", from: "root", hop: 1 },
  ]);
  assert.deepEqual(actor.getSnapshot().context.focus?.ids, ["final"]);
  assert.equal(actor.getSnapshot().context.result?.context, "actual context");

  actor.stop();
});

test("live traces never replace the current selection focus and history stays bounded", () => {
  const actor = createActor(manualMachine, { input: base }).start();

  actor.send({ type: "SELECT", target: { kind: "node", id: "chosen" } });

  const focus = actor.getSnapshot().context.focus;

  for (let i = 0; i < 12; i += 1) {
    actor.send({
      type: "LIVE_TRAIL",
      trail: { id: String(i), kind: "live", t0: i, color: "green", instant: false, steps: [], sel: [String(i)] },
    });
  }

  assert.equal(actor.getSnapshot().context.focus, focus);
  assert.equal(actor.getSnapshot().context.trails.length, 8);

  actor.send({ type: "CLEAR_LIVE" });
  assert.equal(actor.getSnapshot().context.trails.length, 0);

  actor.stop();
});

test("visibility cancellation invalidates pending focus without discarding the selected inspector", () => {
  const actor = createActor(manualMachine, { input: base }).start();

  actor.send({ type: "SELECT", target: { kind: "node", id: "chosen" } });
  actor.send({ type: "CANCEL" });

  assert.equal(actor.getSnapshot().context.focus, null);
  assert.deepEqual(actor.getSnapshot().context.selected, { kind: "node", id: "chosen" });
  assert.equal(actor.getSnapshot().context.inspector, "node");

  actor.stop();
});

test("a failed HTTP recall reaches an honest failure state without a trace or fake result", async () => {
  const failure = new ApiHttpError({
    url: "/v1/recalls",
    status: 503,
    statusText: "Service Unavailable",
    correlationId: "request-7",
    message: "Request failed (503 Service Unavailable)",
  });

  const actor = createActor(manualMachine, { input: { ...base, recall: () => Effect.fail(failure) } }).start();

  actor.send({ type: "SUBMIT", prompt: "remember" });
  await waitFor(actor, (snapshot) => snapshot.matches("FAILED"));

  assert.equal(actor.getSnapshot().context.error, "Request failed (503 Service Unavailable)");
  assert.equal(actor.getSnapshot().context.result, null);
  assert.equal(actor.getSnapshot().context.focus, null);
  assert.deepEqual(actor.getSnapshot().context.trails, []);

  actor.stop();
});
