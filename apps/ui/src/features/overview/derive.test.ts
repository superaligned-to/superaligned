import { describe, expect, it } from "vitest";
import type { RecallEntry } from "../activity/index.ts";
import { keepRate, percent, recallStats, signedPercent, versusAverage } from "./derive.ts";

const recall = (ms: number, used: number, tokens: number): RecallEntry => ({
  at: "2026-11-11T00:00:00Z",
  seq: 0,
  tokenId: "t",
  selectedIds: Array.from({ length: used }, (_, i) => String(i)),
  packedTokens: tokens,
  truncated: false,
  latencyMs: ms,
});

describe("overview derivations", () => {
  it("keeps a rate only when something arrived", () => {
    expect(keepRate([])).toBeNull();
    expect(keepRate([{ arrived: 0, kept: 0 }])).toBeNull();
    expect(
      keepRate([
        { arrived: 10, kept: 1 },
        { arrived: 10, kept: 3 },
      ]),
    ).toBe(0.2);
  });

  it("compares today with the average and guards a zero average", () => {
    expect(versusAverage(5, 0)).toBeNull();
    expect(versusAverage(15, 10)).toBe(0.5);
    expect(signedPercent(0.5)).toBe("+50%");
    expect(signedPercent(-0.25)).toBe("−25%");
  });

  it("summarises recent recalls", () => {
    expect(recallStats([])).toEqual({ n: 0, hitRate: 0, medianMs: null, avgTokens: 0 });

    const s = recallStats([recall(100, 2, 400), recall(300, 0, 200), recall(200, 1, 300)]);

    expect(s.n).toBe(3);
    expect(percent(s.hitRate)).toBe("67%");
    expect(s.medianMs).toBe(200);
    expect(s.avgTokens).toBe(300);
    expect(recallStats([recall(100, 1, 1), recall(300, 1, 1)]).medianMs).toBe(200);
  });
});
