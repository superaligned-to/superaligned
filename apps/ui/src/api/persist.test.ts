import { QueryClient } from "@tanstack/react-query";
import { describe, expect, it } from "vitest";
import { persistCache, restoreCache } from "./persist.ts";

const store = (): Storage => {
  const m = new Map<string, string>();

  return {
    getItem: (k) => m.get(k) ?? null,
    setItem: (k, v) => void m.set(k, v),
    removeItem: (k) => void m.delete(k),
    clear: () => m.clear(),
    key: () => null,
    length: 0,
  };
};

describe("query cache persistence", () => {
  it("restores only the allowed successful reads", async () => {
    const s = store();
    const a = new QueryClient();
    const stop = persistCache(a, s);

    await a.prefetchQuery({ queryKey: ["overview", "ns"], queryFn: () => ({ n: 1 }) });
    await a.prefetchQuery({ queryKey: ["memories", "ns"], queryFn: () => ({ n: 2 }) });
    await new Promise((r) => setTimeout(r, 1_100));
    stop();

    const b = new QueryClient();

    expect(restoreCache(b, s)).toBe(true);
    expect(b.getQueryData(["overview", "ns"])).toEqual({ n: 1 });
    expect(b.getQueryData(["memories", "ns"])).toBeUndefined();
  });

  it("ignores a snapshot older than a day and a corrupt one", () => {
    const s = store();

    s.setItem("memory-ui-cache-v1", JSON.stringify({ at: 0, state: { queries: [], mutations: [] } }));

    expect(restoreCache(new QueryClient(), s, 25 * 3_600_000)).toBe(false);

    s.setItem("memory-ui-cache-v1", "{");

    expect(restoreCache(new QueryClient(), s)).toBe(false);
  });
});
