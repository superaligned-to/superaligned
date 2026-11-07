import { createRootRoute, Outlet } from "@tanstack/react-router";
import { rootSearch } from "../shell/search.ts";
import { Shell } from "../shell/shell.tsx";

export const Route = createRootRoute({
  validateSearch: rootSearch,
  component: () => (
    <Shell>
      <Outlet />
    </Shell>
  ),
  notFoundComponent: () => (
    <div className="page">
      <div className="ui-state" role="alert">
        <p>This page does not exist.</p>
      </div>
    </div>
  ),
});
