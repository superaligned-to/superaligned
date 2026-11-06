import type { ReactNode } from "react";
import { useEffect, useRef } from "react";
import type { Galaxy, GalaxyOpts, GraphPayload } from "../../graph/index.ts";
import { createGalaxy } from "../../graph/index.ts";

type GraphSink = Pick<Galaxy, "load">;

type SynchronizeGraph = (scene: GraphSink, fallback: GraphPayload) => void;

export function createGraphSynchronizer(readGraph: () => GraphPayload | undefined): SynchronizeGraph {
  let loadedScene: GraphSink | null = null;

  let loadedGraph: GraphPayload | null = null;

  return (scene, fallback) => {
    // Query may resolve a refresh before React observes its new cache snapshot.
    const current = readGraph() ?? fallback;

    if (loadedScene !== scene || loadedGraph !== current) {
      scene.load(current);
      loadedScene = scene;
      loadedGraph = current;
    }
  };
}

export function GalaxyStage({ opts, onReady }: { opts: GalaxyOpts; onReady: (g: Galaxy | null) => void }): ReactNode {
  const box = useRef<HTMLDivElement | null>(null);
  const gpu = useRef<HTMLCanvasElement | null>(null);
  const ov = useRef<HTMLCanvasElement | null>(null);
  const cb = useRef(opts);

  cb.current = opts;

  const ready = useRef(onReady);

  ready.current = onReady;

  useEffect(() => {
    const el = box.current;
    const a = gpu.current;
    const b = ov.current;

    if (el === null || a === null || b === null) {
      return;
    }

    const g = createGalaxy(a, b, { onSelect: (target) => cb.current.onSelect?.(target) });
    const resizeStage = (): void => g.resize(el.clientWidth, el.clientHeight);

    resizeStage();

    const ro = typeof ResizeObserver === "function" ? new ResizeObserver(resizeStage) : null;

    ro?.observe(el);
    ready.current(g);

    return () => {
      ro?.disconnect();
      ready.current(null);
      g.destroy();
    };
  }, []);

  return (
    <div ref={box} className="absolute inset-0 overflow-hidden" data-testid="galaxy-stage">
      <canvas ref={gpu} className="absolute inset-0 h-full w-full" />
      <canvas ref={ov} className="absolute inset-0 h-full w-full touch-none" />
    </div>
  );
}
