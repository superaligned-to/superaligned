import { useCallback, useEffect, useMemo, useState } from "react";
import type { ReactNode } from "react";

import { GalaxyStage } from "./components/galaxy-stage";
import type { Galaxy, Target } from "./graph/galaxy-types";
import type { GraphPayload } from "./graph/types";

export default function App(): ReactNode {
  const [galaxy, setGalaxy] = useState<Galaxy | null>(null);
  const [payload, setPayload] = useState<GraphPayload | null>(null);
  const [selected, setSelected] = useState<Target | null>(null);
  const [autoRotate, setAutoRotate] = useState(false);
  const [loading, setLoading] = useState(true);
  const [error, setError] = useState<string | null>(null);

  useEffect(() => {
    const controller = new AbortController();
    fetch("/v1/graph", { signal: controller.signal })
      .then(async (response) => {
        if (!response.ok) throw new Error(`Graph request failed (${response.status})`);
        return response.json() as Promise<GraphPayload>;
      })
      .then((graph) => {
        setPayload(graph);
        setError(null);
      })
      .catch((cause: unknown) => {
        if (!controller.signal.aborted) setError(cause instanceof Error ? cause.message : "Could not load the graph");
      })
      .finally(() => {
        if (!controller.signal.aborted) setLoading(false);
      });
    return () => controller.abort();
  }, []);

  useEffect(() => {
    if (galaxy !== null && payload !== null) galaxy.load(payload);
  }, [galaxy, payload]);

  const onReady = useCallback((next: Galaxy | null) => {
    if (next !== null) next.setMode("3d");
    setGalaxy(next);
  }, []);
  const opts = useMemo(() => ({ onSelect: (target: Target | null) => setSelected(target) }), []);
  const selectedNode = selected?.kind === "node" ? payload?.nodes.find((node) => node.id === selected.id) : undefined;
  const connected = selectedNode === undefined ? [] : (payload?.edges ?? []).filter((edge) => edge.from === selectedNode.id || edge.to === selectedNode.id);
  const related = connected.map((edge) => {
    const id = edge.from === selectedNode?.id ? edge.to : edge.from;
    return { id, kind: edge.kind, node: payload?.nodes.find((node) => node.id === id) };
  });

  return (
    <main className="relative h-dvh min-h-[420px] overflow-hidden bg-[var(--color-page)] text-[var(--color-ink)]">
      <GalaxyStage opts={opts} onReady={onReady} />
      <header className="absolute left-4 top-4 z-10 flex items-center gap-3 rounded-xl border border-[var(--color-edge)] bg-[var(--color-plane)]/95 px-4 py-3 shadow-lg">
        <h1 className="text-sm font-semibold">memory by superaligned</h1>
        {payload && <span className="text-xs text-[var(--color-dim)]">{payload.nodes.length} nodes · {payload.edges.length} links</span>}
      </header>
      <nav aria-label="Graph controls" className="absolute right-4 top-4 z-10 flex gap-2">
        <button className="rounded-lg border border-[var(--color-edge)] bg-[var(--color-plane)] px-3 py-2 text-xs hover:border-[var(--color-accent)]" onClick={() => galaxy?.home()}>Reset view</button>
        <button className="rounded-lg border border-[var(--color-edge)] bg-[var(--color-plane)] px-3 py-2 text-xs hover:border-[var(--color-accent)]" aria-pressed={autoRotate} onClick={() => { const next = !autoRotate; setAutoRotate(next); galaxy?.setAutoRotate(next); }}>{autoRotate ? "Stop rotation" : "Auto-rotate"}</button>
      </nav>
      <p className="absolute bottom-4 left-4 z-10 rounded-lg bg-[var(--color-plane)]/90 px-3 py-2 text-xs text-[var(--color-dim)]">Drag to rotate · scroll to zoom · select a node to inspect</p>
      {loading && <p role="status" className="absolute left-1/2 top-1/2 z-20 -translate-x-1/2 -translate-y-1/2 rounded-lg bg-[var(--color-plane)] px-4 py-3 text-sm">Loading graph…</p>}
      {error && <div role="alert" className="absolute left-1/2 top-1/2 z-20 -translate-x-1/2 -translate-y-1/2 rounded-xl border border-[var(--color-lost)] bg-[var(--color-plane)] p-5 text-sm">{error}</div>}
      {selectedNode && (
        <aside aria-label="Memory inspector" className="absolute bottom-16 right-4 z-10 max-h-[60vh] w-[min(340px,calc(100vw-2rem))] overflow-auto rounded-xl border border-[var(--color-edge)] bg-[var(--color-plane)] p-4 shadow-xl">
          <div className="mb-3 flex items-start justify-between gap-3">
            <h2 className="text-sm font-semibold">{selectedNode.id.replace(/^entity:/, "").replace(/[-_]+/g, " ")}</h2>
            <button aria-label="Close inspector" className="text-xs text-[var(--color-dim)] hover:text-[var(--color-ink)]" onClick={() => { setSelected(null); galaxy?.select(null); }}>Close</button>
          </div>
          <p className="whitespace-pre-wrap break-words text-xs leading-relaxed">{selectedNode.content || "No text available."}</p>
          <dl className="mt-4 grid grid-cols-[auto_1fr] gap-x-4 gap-y-2 border-t border-[var(--color-edge)] pt-3 text-xs">
            <dt className="text-[var(--color-dim)]">Kind</dt><dd>{selectedNode.kind}</dd>
            {selectedNode.category && <><dt className="text-[var(--color-dim)]">Category</dt><dd>{selectedNode.category}</dd></>}
            {selectedNode.created && <><dt className="text-[var(--color-dim)]">Created</dt><dd>{selectedNode.created}</dd></>}
            <dt className="text-[var(--color-dim)]">Connections</dt><dd>{connected.length}</dd>
          </dl>
          {related.length > 0 && <section className="mt-4 border-t border-[var(--color-edge)] pt-3"><h3 className="mb-2 text-xs font-medium">Related nodes</h3><ul className="space-y-2 text-xs">{related.map(({ id, kind, node }, index) => <li key={`${id}-${index}`} className="flex justify-between gap-3"><span className="truncate">{node?.content?.split("\n")[0] || id.replace(/^entity:/, "").replace(/[-_]+/g, " ")}</span><span className="shrink-0 text-[var(--color-dim)]">{kind}</span></li>)}</ul></section>}
        </aside>
      )}
    </main>
  );
}
