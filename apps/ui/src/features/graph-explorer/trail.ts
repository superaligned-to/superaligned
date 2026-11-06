import type { Trail, TrailStep } from "../../graph/index.ts";
import type { RecallJournalEntry, RecallResult, TraceHit } from "./api.ts";
import { journalId } from "./api.ts";

const stepsOf = (walk: readonly TraceHit[]): TrailStep[] =>
  walk.map((hit) => ({
    id: hit.id,
    from: hit.from ?? null,
    hop: hit.hops,
  }));

export function trailOfResult(result: RecallResult, color: string, now: number): Trail {
  const walk = result.trace?.walk ?? [];
  const roots = (result.trace?.merged ?? [])
    .filter((seed) => !walk.some((hit) => hit.id === seed.id))
    .map((seed) => ({ ...seed, hops: 0 }));

  return {
    id: `try:${now}`,
    kind: "try",
    color,
    t0: now,
    instant: false,
    steps: stepsOf([...roots, ...walk]),
    // The packed context, not the pre-pack trace, determines the final selection.
    sel: result.includedMemories.map((hit) => hit.id),
  };
}

export function trailOfEntry(
  entry: RecallJournalEntry,
  color: string,
  now: number,
  kind: "live" | "past" = "live",
): Trail {
  const walk = entry.walk ?? [];
  const roots = entry.seeds
    .filter((seed) => !walk.some((hit) => hit.id === seed.id))
    .map((seed) => ({ ...seed, hops: 0 }));

  return {
    id: journalId(entry),
    kind,
    color,
    t0: now,
    instant: false,
    steps: stepsOf([...roots, ...walk]),
    sel: entry.selectedIds,
  };
}

export function trailIds(trail: Trail): string[] {
  const ids = new Set(trail.sel);

  for (const step of trail.steps) {
    ids.add(step.id);
    if (step.from !== null) {
      ids.add(step.from);
    }
  }

  return [...ids];
}
