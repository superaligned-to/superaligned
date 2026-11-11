import type { DehydratedState, QueryClient } from "@tanstack/react-query";
import { dehydrate, hydrate } from "@tanstack/react-query";

const KEY = "memory-ui-cache-v1";
const MAX_AGE_MS = 24 * 3_600_000;
const WRITE_DELAY_MS = 1_000;
const KEEP = new Set(["overview", "count", "health", "health-ok", "diagnostics", "namespaces"]);

type Snapshot = { at: number; state: DehydratedState };

const read = (store: Storage, now: number): DehydratedState | null => {
  try {
    const raw = store.getItem(KEY);

    if (raw === null) {
      return null;
    }

    const snap = JSON.parse(raw) as Snapshot;

    return now - snap.at < MAX_AGE_MS ? snap.state : null;
  } catch {
    return null;
  }
};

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

    try {
      store.setItem(KEY, JSON.stringify({ at: Date.now(), state } satisfies Snapshot));
    } catch {
      return;
    }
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
