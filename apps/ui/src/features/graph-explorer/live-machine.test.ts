import assert from "node:assert/strict";
import { setImmediate as settle } from "node:timers/promises";
import { onTestFinished, test } from "vitest";
import { createActor, SimulatedClock } from "xstate";
import { ApiTransportError } from "../../api/errors.ts";
import type { JournalQuery, RecallJournalEntry, RecallJournalSlice } from "./api.ts";
import { liveMachine } from "./live-machine.ts";

interface Deferred<T> {
  promise: Promise<T>;

  resolve(value: T): void;

  reject(cause: unknown): void;
}

function deferred<T>(): Deferred<T> {
  let resolvePromise: ((value: T) => void) | undefined;
  let rejectPromise: ((cause: unknown) => void) | undefined;
  // The UI targets ES2022, which does not include Promise.withResolvers.
  const promise = new Promise<T>((resolve, reject) => {
    resolvePromise = resolve;
    rejectPromise = reject;
  });

  return {
    promise,

    resolve(value: T) {
      assert.ok(resolvePromise);
      resolvePromise(value);
    },

    reject(cause: unknown) {
      assert.ok(rejectPromise);
      rejectPromise(cause);
    },
  };
}

function entry(seq: number, sessionKey: string | null = "agent-session", tokenId = "agent-token"): RecallJournalEntry {
  return {
    at: "2026-11-06T00:00:00.000Z",
    seq,
    tokenId,
    namespace: "notes",
    ...(sessionKey === null ? {} : { sessionKey }),
    seeds: [],
    selectedIds: [`memory-${seq}`],
    packedTokens: 1,
    truncated: false,
    latencyMs: 1,
  };
}

function page(entries: RecallJournalEntry[], cursor: string | null = null): RecallJournalSlice {
  return { namespace: "notes", items: entries, nextCursor: cursor, limit: 10, clamped: false };
}

function harness(playMs = 1000) {
  const clock = new SimulatedClock();
  const requests: {
    namespace: string;
    query: JournalQuery;
    signal: AbortSignal;
    reply: Deferred<RecallJournalSlice>;
  }[] = [];
  const plays: {
    entry: RecallJournalEntry;
    signal: AbortSignal;
    reply: Deferred<void>;
  }[] = [];
  const actor = createActor(liveMachine, {
    clock,
    input: {
      namespace: "notes",
      sessionKey: "this-session",
      pollMs: 100,
      playMs,
      readJournal(namespace, query, signal) {
        const reply = deferred<RecallJournalSlice>();
        requests.push({ namespace, query, signal, reply });
        return reply.promise;
      },
      play(value, signal) {
        const reply = deferred<void>();
        plays.push({ entry: value, signal, reply });
        return reply.promise;
      },
    },
  }).start();
  onTestFinished(() => {
    actor.stop();
  });
  return {
    actor,
    clock,
    requests,
    plays,

    request() {
      const request = requests.at(-1);
      assert.ok(request);
      return request;
    },

    playback() {
      const playback = plays.at(-1);
      assert.ok(playback);
      return playback;
    },
  };
}

test("bootstrap captures only the head without replaying existing journal rows", async () => {
  const live = harness();
  assert.equal(live.request().namespace, "notes");
  assert.deepEqual(live.request().query, { limit: 1 });
  live.request().reply.resolve(page([entry(4)], "older-history"));
  await settle();
  assert.equal(live.requests.length, 1);
  assert.equal(live.actor.getSnapshot().context.status, "Waiting for agent recalls");

  live.clock.increment(100);
  assert.deepEqual(live.request().query, { limit: 1 });
  live.request().reply.resolve(page([entry(4)], "older-history"));
  await settle();
  live.clock.increment(900);
  await settle();
  assert.deepEqual(live.plays, []);
  assert.deepEqual(live.actor.getSnapshot().context.history, []);
});

test("catchup retains its original baseline and captured head across five-page poll budgets", async () => {
  const live = harness();
  live.request().reply.resolve(page([entry(0)]));
  await settle();
  live.clock.increment(100);
  live.request().reply.resolve(page([entry(70)], "page-1"));
  await settle();

  for (let pageNumber = 1; pageNumber <= 5; pageNumber += 1) {
    assert.deepEqual(live.request().query, { cursor: `page-${pageNumber}`, limit: 10 });
    const newest = 70 - (pageNumber - 1) * 10 - 1;
    live.request().reply.resolve(
      page(
        Array.from({ length: 10 }, (_, offset) => entry(newest - offset)),
        `page-${pageNumber + 1}`,
      ),
    );
    await settle();
  }
  assert.equal(live.requests.length, 7);
  assert.deepEqual(live.plays, []);
  live.clock.increment(99);
  assert.equal(live.requests.length, 7);
  live.clock.increment(1);
  assert.deepEqual(live.request().query, { cursor: "page-6", limit: 10 });
  live.request().reply.resolve(
    page(
      Array.from({ length: 10 }, (_, offset) => entry(19 - offset)),
      "page-7",
    ),
  );
  await settle();
  assert.deepEqual(live.request().query, { cursor: "page-7", limit: 10 });
  live.request().reply.resolve(
    page(
      Array.from({ length: 10 }, (_, offset) => entry(9 - offset)),
      "before-baseline",
    ),
  );
  await settle();
  live.clock.increment(100);
  assert.deepEqual(live.request().query, { limit: 1 });

  // A row arriving after the captured head belongs to the next transaction.
  live.request().reply.resolve(page([entry(71)], "new-window"));
  await settle();
  live.request().reply.resolve(page([entry(70)], "must-not-follow"));
  await settle();
  live.clock.increment(700);
  await settle();
  assert.equal(live.playback().entry.seq, 52);
  assert.deepEqual(live.actor.getSnapshot().context.history, []);
  live.playback().reply.resolve();
  await settle();
  assert.deepEqual(
    live.actor.getSnapshot().context.history.map((value) => value.seq),
    [52],
  );
});

test("hiding aborts IO and timers, ignores late pages, and resumes the same staged transaction", async () => {
  const live = harness();
  live.request().reply.resolve(page([entry(0)]));
  await settle();
  live.clock.increment(100);
  live.request().reply.resolve(page([entry(4)], "first"));
  await settle();
  live.request().reply.resolve(page([entry(3)], "remaining"));
  await settle();
  const cancelled = live.request();
  live.actor.send({ type: "HIDE" });
  assert.equal(cancelled.signal.aborted, true);
  cancelled.reply.resolve(page([entry(99)]));
  await settle();
  const requestCount = live.requests.length;
  live.clock.increment(10_000);
  assert.equal(live.requests.length, requestCount);
  assert.equal(live.plays.length, 0);

  live.actor.send({ type: "SHOW" });
  assert.deepEqual(live.request().query, { cursor: "remaining", limit: 10 });
  live.request().reply.resolve(page([entry(2), entry(1), entry(0)]));
  await settle();
  for (const seq of [1, 2, 3, 4]) {
    live.clock.increment(1000);
    await settle();
    assert.equal(live.playback().entry.seq, seq);
    live.playback().reply.resolve();
    await settle();
  }
  assert.deepEqual(
    live.actor.getSnapshot().context.history.map((value) => value.seq),
    [4, 3, 2, 1],
  );
});

test("a hidden playback is cancelled without consuming its queue entry or appending late history", async () => {
  const live = harness();
  live.request().reply.resolve(page([entry(0)]));
  await settle();
  live.clock.increment(100);
  live.request().reply.resolve(page([entry(1)]));
  await settle();
  live.clock.increment(900);
  await settle();
  const cancelled = live.playback();
  live.actor.send({ type: "HIDE" });
  assert.equal(cancelled.signal.aborted, true);
  cancelled.reply.resolve();
  await settle();
  assert.deepEqual(live.actor.getSnapshot().context.history, []);
  live.actor.send({ type: "SHOW" });
  live.clock.increment(1000);
  await settle();
  assert.equal(live.plays.length, 2);
  assert.equal(live.playback().entry.seq, 1);
  live.playback().reply.resolve();
  await settle();
  assert.deepEqual(
    live.actor.getSnapshot().context.history.map((value) => value.seq),
    [1],
  );
});

test("pause cancels playback and clears history, queues, and baseline before re-enabling", async () => {
  const live = harness();
  live.request().reply.resolve(page([entry(0)]));
  await settle();
  live.clock.increment(100);
  live.request().reply.resolve(page([entry(2)], "older"));
  await settle();
  live.request().reply.resolve(page([entry(1), entry(0)]));
  await settle();
  live.clock.increment(900);
  await settle();
  live.playback().reply.resolve();
  await settle();
  assert.equal(live.actor.getSnapshot().context.history.length, 1);
  live.clock.increment(1000);
  await settle();
  const cancelled = live.playback();
  const reading = live.request();
  live.actor.send({ type: "PAUSE" });
  assert.equal(cancelled.signal.aborted, true);
  assert.equal(reading.signal.aborted, true);
  cancelled.reply.resolve();
  reading.reply.resolve(page([entry(99)]));
  await settle();
  assert.deepEqual(live.actor.getSnapshot().context.history, []);
  assert.equal(live.actor.getSnapshot().context.status, "Live recalls paused");
  const requestCount = live.requests.length;
  live.clock.increment(10_000);
  assert.equal(live.requests.length, requestCount);
  live.actor.send({ type: "RESUME" });
  assert.deepEqual(live.request().query, { limit: 1 });
  live.request().reply.resolve(page([entry(99)], "old-history"));
  await settle();
  live.clock.increment(1000);
  await settle();
  assert.equal(live.plays.length, 2);
  assert.deepEqual(live.actor.getSnapshot().context.history, []);
});

test("stopping the actor aborts its outstanding request and discards late completion", async () => {
  const live = harness();
  const request = live.request();
  live.actor.stop();
  assert.equal(request.signal.aborted, true);
  request.reply.resolve(page([entry(1)], "history"));
  await settle();
  live.clock.increment(10_000);
  assert.equal(live.requests.length, 1);
  assert.equal(live.plays.length, 0);
  assert.deepEqual(live.actor.getSnapshot().context.history, []);
});

test("only this actor's session is excluded; local-token and unowned sessions still play", async () => {
  const live = harness();
  live.request().reply.resolve(page([entry(0)]));
  await settle();
  live.clock.increment(100);
  live.request().reply.resolve(page([entry(4, "other-session", "local")], "older"));
  await settle();
  live
    .request()
    .reply.resolve(
      page([
        entry(3, "this-session", "remote-token"),
        entry(2, "agent-session", "local"),
        entry(1, null, "local"),
        entry(0),
      ]),
    );
  await settle();
  for (const seq of [1, 2, 4]) {
    live.clock.increment(1000);
    await settle();
    assert.equal(live.playback().entry.seq, seq);
    live.playback().reply.resolve();
    await settle();
  }
  live.clock.increment(1000);
  await settle();
  assert.equal(live.plays.length, 3);
  assert.deepEqual(
    live.actor.getSnapshot().context.history.map((value) => value.seq),
    [4, 2, 1],
  );
});

test("catchup bounds pending and seen memory, caps queued playback at twenty, and history at eight", async () => {
  const live = harness(100_000);
  live.request().reply.resolve(page([entry(0)]));
  await settle();
  live.clock.increment(100);
  live.request().reply.resolve(page([entry(2300)], "page-1"));
  await settle();
  for (let pageNumber = 1; pageNumber <= 230; pageNumber += 1) {
    assert.deepEqual(live.request().query, { cursor: `page-${pageNumber}`, limit: 10 });
    const newest = 2300 - (pageNumber - 1) * 10 - 1;
    live.request().reply.resolve(
      page(
        Array.from({ length: 10 }, (_, offset) => entry(newest - offset)),
        pageNumber === 230 ? null : `page-${pageNumber + 1}`,
      ),
    );
    await settle();
    const context = live.actor.getSnapshot().context;
    assert.ok(context.pending.length <= 20);
    assert.ok(context.queue.length <= 20);
    assert.ok(context.seen.size <= 2000);
    if (pageNumber % 5 === 0 && pageNumber < 230) {
      live.clock.increment(100);
    }
  }
  assert.equal(live.actor.getSnapshot().context.seen.size, 2000);
  assert.equal(live.actor.getSnapshot().context.queue.length, 20);
  assert.equal(live.actor.getSnapshot().context.pending.length, 0);

  for (let index = 0; index < 20; index += 1) {
    live.clock.increment(100_000);
    await settle();
    assert.equal(live.playback().entry.seq, 2281 + index);
    live.playback().reply.resolve();
    await settle();
    assert.equal(live.actor.getSnapshot().context.history.length, Math.min(index + 1, 8));
  }
  live.clock.increment(100_000);
  await settle();
  assert.equal(live.plays.length, 20);
  assert.deepEqual(
    live.actor.getSnapshot().context.history.map((value) => value.seq),
    [2300, 2299, 2298, 2297, 2296, 2295, 2294, 2293],
  );
});

test("expected poll failures remain visible until a successful retry of the same cursor", async () => {
  const live = harness();
  live.request().reply.resolve(page([entry(0)]));
  await settle();
  live.clock.increment(100);
  live.request().reply.resolve(page([entry(2)], "remaining"));
  await settle();
  live.request().reply.reject(
    new ApiTransportError({
      url: "/v1/recalls",
      cause: new Error("offline"),
      message: "Journal is offline",
    }),
  );
  await settle();
  assert.equal(live.actor.getSnapshot().context.error, "Journal is offline");
  live.clock.increment(100);
  assert.deepEqual(live.request().query, { cursor: "remaining", limit: 10 });
  live.request().reply.resolve(page([entry(1), entry(0)]));
  await settle();
  assert.equal(live.actor.getSnapshot().context.error, null);
  live.clock.increment(800);
  await settle();
  assert.equal(live.playback().entry.seq, 1);
});

test("a programming defect reaches the actor error observer instead of becoming an operational error", async () => {
  const live = harness();
  const errors: unknown[] = [];
  live.actor.subscribe({ error: (cause) => errors.push(cause) });
  const defect = new TypeError("broken journal adapter");
  live.request().reply.reject(defect);
  await settle();
  assert.deepEqual(errors, [defect]);
  assert.equal(live.actor.getSnapshot().status, "error");
  assert.equal(live.actor.getSnapshot().context.error, null);
});

test("showing a paused actor does not restart it and resuming while hidden waits for visibility", async () => {
  const live = harness();
  const request = live.request();
  live.actor.send({ type: "PAUSE" });
  assert.equal(request.signal.aborted, true);
  live.actor.send({ type: "HIDE" });
  live.actor.send({ type: "RESUME" });
  live.clock.increment(10_000);
  assert.equal(live.requests.length, 1);
  live.actor.send({ type: "PAUSE" });
  live.actor.send({ type: "SHOW" });
  live.clock.increment(10_000);
  assert.equal(live.requests.length, 1);
  assert.equal(live.actor.getSnapshot().context.status, "Live recalls paused");
  live.actor.send({ type: "RESUME" });
  assert.equal(live.requests.length, 2);
  assert.deepEqual(live.request().query, { limit: 1 });
  live.request().reply.resolve(page([]));
  await settle();
  assert.equal(live.actor.getSnapshot().context.status, "Waiting for agent recalls");
});

test("playback failures retain their entry and remain visible through successful journal polls", async () => {
  const live = harness();
  live.request().reply.resolve(page([entry(0)]));
  await settle();
  live.clock.increment(100);
  live.request().reply.resolve(page([entry(1)]));
  await settle();
  live.clock.increment(900);
  await settle();
  live.playback().reply.reject(
    new ApiTransportError({
      url: "/v1/graph",
      cause: new Error("offline"),
      message: "Graph refresh is offline",
    }),
  );
  await settle();
  assert.deepEqual(live.actor.getSnapshot().context.history, []);
  assert.equal(live.actor.getSnapshot().context.error, "Graph refresh is offline");
  live.request().reply.resolve(page([entry(1)]));
  await settle();
  assert.equal(live.actor.getSnapshot().context.error, "Graph refresh is offline");
  live.clock.increment(1000);
  await settle();
  assert.equal(live.playback().entry.seq, 1);
  live.playback().reply.resolve();
  await settle();
  assert.equal(live.actor.getSnapshot().context.error, null);
  assert.deepEqual(
    live.actor.getSnapshot().context.history.map((value) => value.seq),
    [1],
  );
});

test("stopping during graph refresh aborts playback and prevents late history updates", async () => {
  const live = harness();
  live.request().reply.resolve(page([entry(0)]));
  await settle();
  live.clock.increment(100);
  live.request().reply.resolve(page([entry(1)]));
  await settle();
  live.clock.increment(900);
  await settle();
  const playback = live.playback();
  live.actor.stop();
  assert.equal(playback.signal.aborted, true);
  playback.reply.resolve();
  await settle();
  assert.deepEqual(live.actor.getSnapshot().context.history, []);
  live.clock.increment(10_000);
  assert.equal(live.plays.length, 1);
});
