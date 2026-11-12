import type { DehydratedState, QueryClient } from "@tanstack/react-query";
import { dehydrate, hydrate } from "@tanstack/react-query";
import { bestEffort } from "./best-effort.ts";

const KEY = "memory-ui-cache-v2";
const MAX_AGE_MS = 24 * 3_600_000;
const WRITE_DELAY_MS = 1_000;
const KEEP = new Set(["overview", "count", "diagnostics", "namespaces"]);

type Snapshot = { at: number; state: DehydratedState };

const isDehydrated = (v: unknown): v is DehydratedState =>
  typeof v === "object" && v !== null && "queries" in v && Array.isArray(v.queries) && "mutations" in v;

const isSnapshot = (v: unknown): v is Snapshot =>
  typeof v === "object" && v !== null && "at" in v && typeof v.at === "number" && "state" in v && isDehydrated(v.state);

const read = (store: Storage, now: number): DehydratedState | null =>
  bestEffort(
    "read the saved query cache",
    () => {
      const raw = store.getItem(KEY);

      if (raw === null) {
        return null;
      }

      const snap: unknown = JSON.parse(raw);

      return isSnapshot(snap) && now - snap.at < MAX_AGE_MS ? snap.state : null;
    },
    null,
  );

export const restoreCache = (qc: QueryClient, store: Storage, now: number = Date.now()): boolean => {
  const state = read(store, now);

  if (state === null) {
    return false;
  }

  hydrate(qc, state);

  return true;
};

export const persistCache = (qc: QueryClient, store: Storage): (() => void) => {
  let timer: ReturnType<typeof setTimeout> | undefined;

  const write = (): void => {
    timer = undefined;

    const state = dehydrate(qc, {
      shouldDehydrateQuery: (q) => q.state.status === "success" && KEEP.has(String(q.queryKey[0])),
    });

    bestEffort(
      "save the query cache",
      () => store.setItem(KEY, JSON.stringify({ at: Date.now(), state } satisfies Snapshot)),
      undefined,
    );
  };

  const off = qc.getQueryCache().subscribe((e) => {
    if (e.type === "updated" && e.action.type === "success" && timer === undefined) {
      timer = setTimeout(write, WRITE_DELAY_MS);
    }
  });

  return () => {
    off();
    clearTimeout(timer);
  };
};
