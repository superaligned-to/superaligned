import { useQuery } from "@tanstack/react-query";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import type { ReactElement, ReactNode } from "react";
import { useState } from "react";
import { useRequest } from "../api/context.tsx";
import { Select } from "../controls/select.tsx";
import { applyTheme, currentTheme, saveTheme, type Theme } from "../design/theme.ts";
import { overviewQueries } from "../features/overview/index.ts";
import { useNamespaces } from "./namespaces.ts";
import { withNamespace } from "./search.ts";

const SECTIONS = [
  { to: "/", label: "Overview" },
  { to: "/memories", label: "Memories" },
  { to: "/activity", label: "Activity" },
  { to: "/ingestion", label: "Ingestion" },
  { to: "/graph", label: "Graph" },
] as const;

function NamespacePicker(): ReactElement | null {
  const names = useNamespaces();

  const { namespace } = useSearch({ from: "__root__" });

  const navigate = useNavigate();

  if (!names || names.length === 0) {
    return null;
  }

  if (names.length === 1) {
    return <span className="shell__namespace mono">{names[0]}</span>;
  }

  return (
    <Select
      label="Namespace"
      hideLabel
      value={namespace ?? names[0] ?? ""}
      options={names.map((n) => ({ value: n, label: n }))}
      onChange={(next) => void navigate({ to: ".", search: (prev) => ({ ...prev, namespace: next }) })}
    />
  );
}

function Status(): ReactElement {
  const req = useRequest();

  const health = useQuery({ ...overviewQueries(req, undefined).health, refetchInterval: 15_000 });

  const state = health.isError ? "down" : health.data ? (health.data.ok ? "ok" : "warn") : "idle";

  const label = { down: "Offline", ok: "Healthy", warn: "Degraded", idle: "Checking" }[state];

  return (
    <span className="shell__status" role="status">
      <span className={`shell__dot shell__dot--${state}`} aria-hidden="true" />
      {label}
    </span>
  );
}

function ThemeToggle(): ReactElement {
  const [theme, setTheme] = useState<Theme>(currentTheme);

  const next: Theme = theme === "dark" ? "light" : "dark";

  return (
    <button
      type="button"
      className="shell__icon"
      aria-label={`Switch to ${next} mode`}
      title={`Switch to ${next} mode`}
      onClick={() => {
        applyTheme(next);
        saveTheme(next);
        setTheme(next);
      }}
    >
      <svg viewBox="0 0 16 16" width="16" height="16" aria-hidden="true">
        <circle cx="8" cy="8" r="5.5" fill="none" stroke="currentColor" strokeWidth="1.5" />
        <path d={theme === "dark" ? "M8 2.5a5.5 5.5 0 0 1 0 11z" : "M8 2.5a5.5 5.5 0 0 0 0 11z"} fill="currentColor" />
      </svg>
    </button>
  );
}

export function Shell({ children }: { children: ReactNode }): ReactElement {
  return (
    <div className="shell">
      <header className="shell__bar" data-drag-region>
        <Link to="/" search={withNamespace} className="shell__brand" aria-label="memory, overview">
          <span className="shell__mark" aria-hidden="true" />
          <span className="shell__word">memory</span>
        </Link>
        <nav className="shell__nav" aria-label="Sections">
          <ul className="shell__links">
            {SECTIONS.map((s) => (
              <li key={s.to}>
                <Link
                  to={s.to}
                  search={withNamespace}
                  className="shell__link"
                  activeProps={{ className: "shell__link shell__link--active", "aria-current": "page" }}
                  activeOptions={{ exact: s.to === "/", includeSearch: false }}
                >
                  {s.label}
                </Link>
              </li>
            ))}
          </ul>
        </nav>
        <div className="shell__tools">
          <NamespacePicker />
          <Status />
          <ThemeToggle />
        </div>
      </header>
      <main className="shell__main">{children}</main>
    </div>
  );
}
