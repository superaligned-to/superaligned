import { createRootRoute, Outlet } from "@tanstack/react-router";

export const Route = createRootRoute({
  component: Outlet,
  notFoundComponent: () => (
    <main className="memory-app">
      <section className="graph-notice graph-panel" role="alert">
        This page does not exist. Open /graph to explore memory.
      </section>
    </main>
  ),
});
