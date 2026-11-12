import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { RouterProvider } from "@tanstack/react-router";
import type { ReactNode } from "react";
import { Component, StrictMode } from "react";
import { createRoot } from "react-dom/client";
import { bestEffort } from "./api/best-effort.ts";
import { persistCache, restoreCache } from "./api/persist.ts";
import { applyTheme, resolveTheme } from "./design/theme.ts";
import { createAppRouter } from "./router.ts";
import { bindDesktop } from "./shell/desktop.ts";
import "@fontsource-variable/geist";
import "./design/tokens.css";
import "./controls/styles.css";
import "./charts/charts.css";
import "./shell/side.css";
import "./shell/layout.css";
import "./index.css";

const queryClient = new QueryClient({ defaultOptions: { queries: { gcTime: 600_000 } } });

applyTheme(resolveTheme());
bindDesktop(window, document.documentElement);
document.documentElement.dataset.boot = "";
setTimeout(() => delete document.documentElement.dataset.boot, 900);

bestEffort(
  "restore and persist the query cache",
  () => {
    restoreCache(queryClient, localStorage);
    persistCache(queryClient, localStorage);
  },
  undefined,
);

const router = createAppRouter();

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
