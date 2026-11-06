import type { GraphPayload } from "./types";
export type Rel = "derived_from" | "supersedes" | "about" | "co_occurs";
export type Target = { kind: "node"; id: string } | { kind: "cluster"; id: number };
export interface GalaxyOpts { onSelect?(target: Target | null): void }
export interface Galaxy {
  setMode(mode: "2d" | "3d"): void;
  load(payload: GraphPayload): void;
  setAutoRotate(on: boolean): void;
  select(target: Target | null): void;
  resize(width: number, height: number): void;
  home(): void;
  destroy(): void;
}
