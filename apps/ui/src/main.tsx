import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createRouter, RouterProvider } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { Component, StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { routeTree } from "./routeTree.gen.ts";
import "@fontsource-variable/geist";
import "./controls/styles.css";
import "./index.css";

const queryClient = new QueryClient();

document.documentElement.dataset.theme = "dark";

const router = createRouter({ routeTree });

declare module "@tanstack/react-router" {
  interface Register {
    router: typeof router;
  }
}

class AppBoundary extends Component<{ children: ReactNode }, { error: Error | null }> {
  override state: { error: Error | null } = { error: null };

  static getDerivedStateFromError(error: unknown): { error: Error } {
    return {
      error: error instanceof Error ? error : new Error("The graph encountered an unexpected error", { cause: error }),
    };
  }

  override render(): ReactNode {
    return this.state.error ? (
      <main className="memory-app">
        <section className="graph-notice graph-panel error-notice" role="alert">
          <p>The graph stopped after an unexpected error.</p>
          <p>{this.state.error.message}</p>
        </section>
      </main>
    ) : (
      this.props.children
    );
  }
}

const root = document.getElementById("root");
if (root === null) {
  throw new Error("Missing application root");
}

createRoot(root).render(
  <StrictMode>
    <AppBoundary>
      <QueryClientProvider client={queryClient}>
        <RouterProvider router={router} />
      </QueryClientProvider>
    </AppBoundary>
  </StrictMode>,
);
