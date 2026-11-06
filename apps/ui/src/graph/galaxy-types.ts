import type { GraphPayload } from "./payload.ts";

export type Target = { kind: "node"; id: string } | { kind: "cluster"; id: number };

export interface TrailStep {
  id: string;
  from: string | null;
  hop: number;
}

export interface Trail {
  id: string;
  kind: "live" | "past" | "try";
  color: string;
  steps: readonly TrailStep[];
  sel: readonly string[];
  instant: boolean;
  t0: number;
}

export interface GalaxyOpts {
  onSelect?(target: Target | null): void;
}

export interface Galaxy {
  load(payload: GraphPayload): void;

  setAutoRotate(on: boolean): void;

  setLabelsVisible(visible: boolean): void;

  select(target: Target | null): void;

  setTrails(trails: readonly Trail[]): void;

  setMatches(ids: readonly string[]): void;

  focus(ids: readonly string[], ms?: number): void;

  resize(width: number, height: number): void;

  home(): void;

  destroy(): void;
}
