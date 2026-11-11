import type { RecallEntry } from "../activity/index.ts";

export type Day = { arrived: number; kept: number };

export const keepRate = (days: readonly Day[]): number | null => {
  const arrived = days.reduce((a, d) => a + d.arrived, 0);

  return arrived === 0 ? null : days.reduce((a, d) => a + d.kept, 0) / arrived;
};

export const versusAverage = (today: number, avg: number): number | null => (avg === 0 ? null : today / avg - 1);

const median = (xs: readonly number[]): number | null => {
  if (xs.length === 0) {
    return null;
  }

  const s = [...xs].sort((a, b) => a - b);

  const mid = Math.floor(s.length / 2);

  return s.length % 2 === 1 ? (s[mid] ?? null) : ((s[mid - 1] ?? 0) + (s[mid] ?? 0)) / 2;
};

export type RecallStats = { n: number; hitRate: number; medianMs: number | null; avgTokens: number };

export const recallStats = (items: readonly RecallEntry[]): RecallStats => ({
  n: items.length,
  hitRate: items.length === 0 ? 0 : items.filter((r) => r.selectedIds.length > 0).length / items.length,
  medianMs: median(items.map((r) => r.latencyMs)),
  avgTokens: items.length === 0 ? 0 : items.reduce((a, r) => a + r.packedTokens, 0) / items.length,
});

export const percent = (r: number): string => `${Math.round(r * 100)}%`;

export const signedPercent = (r: number): string => `${r >= 0 ? "+" : "−"}${Math.round(Math.abs(r) * 100)}%`;
