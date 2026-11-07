import { Effect } from "effect";
import { assign, fromPromise, setup } from "xstate";
import type { ApiError } from "../../api/errors.ts";
import { apiErrorMessage, isApiError } from "../../api/errors.ts";
import type { Target, Trail } from "../../graph/index.ts";
import type { RecallInput, RecallJournalEntry, RecallResult } from "./api.ts";
import { trailIds, trailOfEntry, trailOfResult } from "./trail.ts";

type Input = {
  namespace: string;
  sessionKey: string;
  recall: (input: RecallInput) => Effect.Effect<RecallResult, ApiError>;
  ensureNodes: (ids: readonly string[], namespace: string, signal: AbortSignal) => Promise<void>;
  now: () => number;
  manualColor: string;
  liveColor: string;
};

type Focus = { revision: number; ids: readonly string[] };

type Context = Input & {
  prompt: string;
  selected: Target | null;
  inspector: "node" | "recall" | "history" | null;
  result: RecallResult | null;
  liveDetail: RecallJournalEntry | null;
  error: string | null;
  trails: Trail[];
  pending: Trail | null;
  focus: Focus | null;
  revision: number;
};

type Event =
  | { type: "SUBMIT"; prompt: string }
  | { type: "SELECT"; target: Target | null }
  | { type: "HISTORY"; entry: RecallJournalEntry }
  | { type: "CLOSE" }
  | { type: "CANCEL" }
  | { type: "LIVE_TRAIL"; trail: Trail }
  | { type: "CLEAR_LIVE" }
  | { type: "FOCUS_APPLIED"; revision: number };

type RecallOutcome = { status: "success"; result: RecallResult } | { status: "failure"; message: string };

const append = (trails: readonly Trail[], trail: Trail): Trail[] =>
  [...trails.filter((item) => item.id !== trail.id), trail].slice(-8);

// XState's optional metadata carries inference without asserting unchecked values.
const machineTypes: { input?: Input; context?: Context; events?: Event } = {};

export const manualMachine = setup({
  types: machineTypes,
  actors: {
    recall: fromPromise<RecallOutcome, { ports: Input; prompt: string }>(({ input, signal }) =>
      Effect.runPromise(
        input.ports
          .recall({
            prompt: input.prompt,
            namespace: input.ports.namespace,
            sessionKey: input.ports.sessionKey,
            trace: true,
          })
          .pipe(
            Effect.match({
              onFailure: (error): RecallOutcome => ({ status: "failure", message: apiErrorMessage(error) }),
              onSuccess: (result): RecallOutcome => ({ status: "success", result }),
            }),
          ),
        { signal },
      ),
    ),

    resolveGraph: fromPromise<void, { ports: Input; trail: Trail | null }>(async ({ input, signal }) => {
      if (input.trail) {
        await input.ports.ensureNodes(trailIds(input.trail), input.ports.namespace, signal);
      }
    }),
  },
  actions: {
    select: assign(({ context, event }) => {
      if (event.type !== "SELECT") {
        return {};
      }

      const revision = context.revision + 1;

      return {
        selected: event.target,
        inspector: event.target?.kind === "node" ? "node" : null,
        result: null,
        liveDetail: null,
        pending: null,
        error: null,
        revision,
        focus: event.target?.kind === "node" ? { revision, ids: [event.target.id] } : null,
      };
    }),

    close: assign(({ context }) => ({
      selected: null,
      inspector: null,
      pending: null,
      focus: null,
      revision: context.revision + 1,
      error: null,
    })),

    cancel: assign(({ context }) => ({
      pending: null,
      focus: null,
      revision: context.revision + 1,
      inspector: context.inspector === "recall" && context.result === null ? null : context.inspector,
    })),

    submit: assign(({ context, event }) =>
      event.type === "SUBMIT"
        ? {
            prompt: event.prompt.trim(),
            selected: null,
            inspector: "recall",
            result: null,
            liveDetail: null,
            pending: null,
            focus: null,
            error: null,
            revision: context.revision + 1,
          }
        : {},
    ),

    history: assign(({ context, event }) =>
      event.type === "HISTORY"
        ? {
            selected: null,
            inspector: "history",
            result: null,
            liveDetail: event.entry,
            pending: trailOfEntry(event.entry, context.liveColor, context.now(), "past"),
            focus: null,
            error: null,
            revision: context.revision + 1,
          }
        : {},
    ),

    commitTrail: assign(({ context }) => {
      if (!context.pending) {
        return {};
      }

      const trail = { ...context.pending, t0: context.now() };

      return {
        trails: append(context.trails, trail),
        pending: null,
        focus: context.inspector === "recall" ? { revision: context.revision, ids: trail.sel } : null,
      };
    }),

    failure: ({ event }) => {
      if ("error" in event && !isApiError(event.error)) {
        throw event.error;
      }
    },
  },
}).createMachine({
  id: "manual-recall",
  initial: "READY",
  context: ({ input }) => ({
    ...input,
    prompt: "",
    selected: null,
    inspector: null,
    result: null,
    liveDetail: null,
    error: null,
    trails: [],
    pending: null,
    focus: null,
    revision: 0,
  }),
  on: {
    SELECT: { target: ".READY", actions: "select" },
    CLOSE: { target: ".READY", actions: "close" },
    CANCEL: { target: ".READY", actions: "cancel" },
    SUBMIT: {
      target: ".RECALLING",
      reenter: true,
      guard: ({ event }) => event.prompt.trim().length > 0,
      actions: "submit",
    },
    HISTORY: { target: ".RESOLVING_GRAPH", reenter: true, actions: "history" },
    LIVE_TRAIL: { actions: assign(({ context, event }) => ({ trails: append(context.trails, event.trail) })) },
    CLEAR_LIVE: {
      actions: assign(({ context }) => ({ trails: context.trails.filter((trail) => trail.kind !== "live") })),
    },
    FOCUS_APPLIED: {
      actions: assign(({ context, event }) => (event.revision === context.focus?.revision ? { focus: null } : {})),
    },
  },
  states: {
    READY: {},
    RECALLING: {
      invoke: {
        src: "recall",
        input: ({ context }) => ({ ports: context, prompt: context.prompt }),
        onDone: [
          {
            guard: ({ event }) => event.output.status === "success",
            target: "RESOLVING_GRAPH",
            actions: assign(({ context, event }) =>
              event.output.status === "success"
                ? {
                    result: event.output.result,
                    pending: trailOfResult(event.output.result, context.manualColor, context.now()),
                  }
                : {},
            ),
          },
          {
            target: "FAILED",
            actions: assign(({ event }) => ({
              error: event.output.status === "failure" ? event.output.message : null,
            })),
          },
        ],
        // The Effect handles expected failures above; a rejected actor is a defect.
        onError: {
          target: "FAILED",
          actions: ({ event }) => {
            throw event.error;
          },
        },
      },
    },
    RESOLVING_GRAPH: {
      invoke: {
        src: "resolveGraph",
        input: ({ context }) => ({ ports: context, trail: context.pending }),
        onDone: { target: "COMPLETE", actions: "commitTrail" },
        onError: {
          target: "FAILED",
          actions: ["failure", assign(({ event }) => ({ error: apiErrorMessage(event.error), pending: null }))],
        },
      },
    },
    COMPLETE: {},
    FAILED: {},
  },
});
