import { assign, fromPromise, setup } from "xstate";
import { apiErrorMessage, isApiError } from "../../api/errors.ts";
import type { RecallLogQuery, RecallLogEntry, RecallLogSlice } from "./api.ts";
import { compareEntries, recallLogId } from "./api.ts";

const PAGE_LIMIT = 10;

const MAX_PAGES = 5;

const QUEUE_CAP = 20;

const HISTORY_CAP = 8;

const SEEN_CAP = 2000;

interface LiveInput {
  namespace: string;
  sessionKey: string;

  readRecallLog(namespace: string, query: RecallLogQuery, signal: AbortSignal): Promise<RecallLogSlice>;

  play(entry: RecallLogEntry, signal: AbortSignal): Promise<void>;

  pollMs?: number;
  playMs?: number;
}

type LiveEvent = { type: "PAUSE" } | { type: "RESUME" } | { type: "HIDE" } | { type: "SHOW" };

interface LiveContext {
  input: LiveInput;
  hidden: boolean;
  bootstrapped: boolean;
  // These are a frozen catchup transaction, not a second recallLog cache.
  baseline: RecallLogEntry | undefined;
  windowHead: RecallLogEntry | undefined;
  cursor: string | undefined;
  pagesRead: number;
  pending: readonly RecallLogEntry[];
  queue: readonly RecallLogEntry[];
  seen: ReadonlySet<string>;
  skipped: number;
  history: readonly RecallLogEntry[];
  pollError: string | null;
  playError: string | null;
  error: string | null;
  status: string;
}

interface ReadInput {
  namespace: string;
  query: RecallLogQuery;
  readRecallLog: LiveInput["readRecallLog"];
}

interface PlayInput {
  entry: RecallLogEntry;
  play: LiveInput["play"];
}

interface StagedEntries {
  pending: readonly RecallLogEntry[];
  seen: ReadonlySet<string>;
  skipped: number;
}

function stageEntries(context: LiveContext, entries: readonly RecallLogEntry[]): StagedEntries {
  const seen = new Set(context.seen);
  const pending = [...context.pending];

  for (const entry of entries) {
    const id = recallLogId(entry);
    if (seen.has(id)) {
      continue;
    }

    seen.add(id);
    while (seen.size > SEEN_CAP) {
      const oldest = seen.values().next();
      if (oldest.done) {
        throw new Error("Live recall seen-set unexpectedly became empty");
      }

      seen.delete(oldest.value);
    }

    if (entry.sessionKey !== context.input.sessionKey) {
      pending.push(entry);
    }
  }

  pending.sort(compareEntries);
  const dropped = Math.max(0, pending.length - QUEUE_CAP);
  if (dropped > 0) {
    pending.splice(0, dropped);
  }

  return { pending, seen, skipped: context.skipped + dropped };
}

function completeWindow(context: LiveContext, head: RecallLogEntry, staged: StagedEntries) {
  const queue = [...context.queue, ...staged.pending].sort(compareEntries);
  const dropped = Math.max(0, queue.length - QUEUE_CAP);
  if (dropped > 0) {
    queue.splice(0, dropped);
  }

  return {
    seen: staged.seen,
    skipped: staged.skipped + dropped,
    queue,
    pending: [],
    baseline: head,
    windowHead: undefined,
    cursor: undefined,
  };
}

function waitingStatus(context: LiveContext) {
  return context.skipped > 0
    ? `Waiting for agent recalls (${context.skipped} older traces skipped)`
    : "Waiting for agent recalls";
}

function expectedErrorMessage(cause: unknown) {
  if (!isApiError(cause)) {
    throw cause;
  }

  return apiErrorMessage(cause);
}

const machineTypes: {
  context?: LiveContext;
  input?: LiveInput;
  events?: LiveEvent;
} = {};

export const liveMachine = setup({
  types: machineTypes,
  actors: {
    readRecallLog: fromPromise<RecallLogSlice, ReadInput>(({ input, signal }) =>
      input.readRecallLog(input.namespace, input.query, signal),
    ),

    playEntry: fromPromise<RecallLogEntry, PlayInput>(async ({ input, signal }) => {
      signal.throwIfAborted();
      await input.play(input.entry, signal);
      signal.throwIfAborted();
      return input.entry;
    }),
  },
  delays: {
    POLL_DELAY: ({ context }) => context.input.pollMs ?? 2000,
    PLAY_DELAY: ({ context }) => context.input.playMs ?? 2800,
  },
  guards: {
    needsBootstrap: ({ context }) => !context.bootstrapped,
    hasDrain: ({ context }) => context.windowHead !== undefined && context.cursor !== undefined,
    canReadPage: ({ context }) =>
      context.windowHead !== undefined && context.cursor !== undefined && context.pagesRead < MAX_PAGES,
    hasQueuedEntry: ({ context }) => context.queue.length > 0,
    isHidden: ({ context }) => context.hidden,
  },
  actions: {
    beginPoll: assign({ pagesRead: 0 }),
    pause: assign({
      bootstrapped: false,
      baseline: undefined,
      windowHead: undefined,
      cursor: undefined,
      pagesRead: 0,
      pending: [],
      queue: [],
      seen: () => new Set<string>(),
      skipped: 0,
      history: [],
      pollError: null,
      playError: null,
      error: null,
      status: "Live recalls paused",
    }),
    hide: assign({ hidden: true, status: "Live recalls suspended while hidden" }),
    rememberHidden: assign({ hidden: true }),
    rememberVisible: assign({ hidden: false }),
    show: assign({
      hidden: false,
      status: ({ context }) =>
        context.playError !== null
          ? "Could not play live recall"
          : context.pollError !== null
            ? "Could not read live recalls"
            : context.bootstrapped
              ? waitingStatus(context)
              : "Connecting to live recalls",
    }),
    resumeHidden: assign({ status: "Live recalls suspended while hidden" }),
    resume: assign({ status: "Connecting to live recalls" }),
    markWaiting: assign({
      status: ({ context }) =>
        context.bootstrapped && context.error === null ? waitingStatus(context) : context.status,
    }),
  },
}).createMachine({
  id: "LIVE_RECALLS",
  initial: "ACTIVE",
  context: ({ input }) => ({
    input,
    hidden: false,
    bootstrapped: false,
    baseline: undefined,
    windowHead: undefined,
    cursor: undefined,
    pagesRead: 0,
    pending: [],
    queue: [],
    seen: new Set<string>(),
    skipped: 0,
    history: [],
    pollError: null,
    playError: null,
    error: null,
    status: "Connecting to live recalls",
  }),
  states: {
    ACTIVE: {
      type: "parallel",
      on: {
        PAUSE: { target: "PAUSED", actions: "pause" },
        HIDE: { target: "HIDDEN", actions: "hide" },
      },
      states: {
        POLLING: {
          initial: "ROUTING",
          states: {
            ROUTING: {
              entry: "beginPoll",
              always: [
                { guard: "needsBootstrap", target: "BOOTSTRAPPING" },
                { guard: "hasDrain", target: "READING_PAGE" },
                { target: "READING_HEAD" },
              ],
            },
            BOOTSTRAPPING: {
              invoke: {
                src: "readRecallLog",
                input: ({ context }) => ({
                  namespace: context.input.namespace,
                  query: { limit: 1 },
                  readRecallLog: context.input.readRecallLog,
                }),
                onDone: {
                  target: "WAITING",
                  actions: assign(({ context, event }) => ({
                    baseline: event.output.items[0],
                    bootstrapped: true,
                    pollError: null,
                    error: context.playError,
                    status: "Waiting for agent recalls",
                  })),
                },
                onError: {
                  target: "WAITING",
                  actions: assign(({ context, event }) => {
                    const message = expectedErrorMessage(event.error);
                    return {
                      pollError: message,
                      error: context.playError ?? message,
                      status: "Could not read live recalls",
                    };
                  }),
                },
              },
            },
            READING_HEAD: {
              invoke: {
                src: "readRecallLog",
                input: ({ context }) => ({
                  namespace: context.input.namespace,
                  query: { limit: 1 },
                  readRecallLog: context.input.readRecallLog,
                }),
                onDone: {
                  target: "CHECKING_DRAIN",
                  actions: assign(({ context, event }) => {
                    const cleared = {
                      pollError: null,
                      error: context.playError,
                      status: context.pollError === null ? context.status : waitingStatus(context),
                    };
                    const head = event.output.items[0];
                    if (
                      head === undefined ||
                      (context.baseline !== undefined && compareEntries(head, context.baseline) <= 0)
                    ) {
                      return cleared;
                    }

                    const staged = stageEntries(context, [head]);
                    if (event.output.nextCursor === null) {
                      return { ...cleared, ...completeWindow(context, head, staged) };
                    }

                    return { ...cleared, ...staged, windowHead: head, cursor: event.output.nextCursor };
                  }),
                },
                onError: {
                  target: "WAITING",
                  actions: assign(({ context, event }) => {
                    const message = expectedErrorMessage(event.error);
                    return {
                      pollError: message,
                      error: context.playError ?? message,
                      status: "Could not read live recalls",
                    };
                  }),
                },
              },
            },
            READING_PAGE: {
              invoke: {
                src: "readRecallLog",
                input: ({ context }) => {
                  if (context.cursor === undefined) {
                    throw new Error("Live recall drain requires a cursor");
                  }

                  return {
                    namespace: context.input.namespace,
                    query: { cursor: context.cursor, limit: PAGE_LIMIT },
                    readRecallLog: context.input.readRecallLog,
                  };
                },
                onDone: {
                  target: "CHECKING_DRAIN",
                  actions: assign(({ context, event }) => {
                    const head = context.windowHead;
                    if (head === undefined) {
                      throw new Error("Live recall drain requires its captured head");
                    }

                    const boundary = event.output.items.findIndex(
                      (entry) => context.baseline !== undefined && compareEntries(entry, context.baseline) <= 0,
                    );
                    const staged = stageEntries(
                      context,
                      boundary < 0 ? event.output.items : event.output.items.slice(0, boundary),
                    );
                    const cleared = {
                      pagesRead: context.pagesRead + 1,
                      pollError: null,
                      error: context.playError,
                      status: context.pollError === null ? context.status : waitingStatus(context),
                    };
                    if (boundary >= 0 || event.output.nextCursor === null) {
                      return { ...cleared, ...completeWindow(context, head, staged) };
                    }

                    // Commit the next cursor only with its staged page. An aborted
                    // invocation leaves the previous cursor and pending rows intact.
                    return { ...cleared, ...staged, cursor: event.output.nextCursor };
                  }),
                },
                onError: {
                  target: "WAITING",
                  actions: assign(({ context, event }) => {
                    const message = expectedErrorMessage(event.error);
                    return {
                      pollError: message,
                      error: context.playError ?? message,
                      status: "Could not read live recalls",
                    };
                  }),
                },
              },
            },
            CHECKING_DRAIN: {
              always: [{ guard: "canReadPage", target: "READING_PAGE" }, { target: "WAITING" }],
            },
            WAITING: {
              after: { POLL_DELAY: "ROUTING" },
            },
          },
        },
        PLAYBACK: {
          initial: "WAITING",
          states: {
            WAITING: {
              after: { PLAY_DELAY: "CHOOSING" },
            },
            CHOOSING: {
              always: [
                { guard: "hasQueuedEntry", target: "PLAYING" },
                { target: "WAITING", actions: "markWaiting" },
              ],
            },
            PLAYING: {
              invoke: {
                src: "playEntry",
                input: ({ context }) => {
                  const entry = context.queue[0];
                  if (entry === undefined) {
                    throw new Error("Live recall playback requires a queued entry");
                  }

                  return { entry, play: context.input.play };
                },
                onDone: {
                  target: "WAITING",
                  actions: assign(({ context, event }) => {
                    const entry = event.output;
                    const id = recallLogId(entry);
                    return {
                      queue: context.queue.filter((queued) => recallLogId(queued) !== id),
                      history: [entry, ...context.history.filter((previous) => recallLogId(previous) !== id)].slice(
                        0,
                        HISTORY_CAP,
                      ),
                      playError: null,
                      error: context.pollError,
                      status: `${entry.selectedIds.length} ${entry.selectedIds.length === 1 ? "memory" : "memories"} recalled`,
                    };
                  }),
                },
                onError: {
                  target: "WAITING",
                  actions: assign(({ event }) => {
                    const message = expectedErrorMessage(event.error);
                    return { playError: message, error: message, status: "Could not play live recall" };
                  }),
                },
              },
            },
          },
        },
      },
    },
    HIDDEN: {
      on: {
        SHOW: { target: "ACTIVE", actions: "show" },
        PAUSE: { target: "PAUSED", actions: "pause" },
      },
    },
    PAUSED: {
      on: {
        HIDE: { actions: "rememberHidden" },
        SHOW: { actions: "rememberVisible" },
        RESUME: [
          { guard: "isHidden", target: "HIDDEN", actions: "resumeHidden" },
          { target: "ACTIVE", actions: "resume" },
        ],
      },
    },
  },
});
