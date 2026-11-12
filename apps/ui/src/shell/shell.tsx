import { useQuery } from "@tanstack/react-query";
import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import type { ReactElement, ReactNode } from "react";
import { useState } from "react";
import { bestEffort } from "../api/best-effort.ts";
import { useRequest } from "../api/context.tsx";
import { Select } from "../controls/select.tsx";
import { Icon, type IconName, Logo } from "../design/icons.tsx";
import { applyTheme, currentTheme, saveTheme, type Theme } from "../design/theme.ts";
import { overviewQueries } from "../features/overview/index.ts";
import { useNamespaces } from "./namespaces.ts";
import { withNamespace } from "./search.ts";

const SECTIONS: readonly {
  to: "/" | "/memories" | "/activity" | "/ingestion" | "/graph";
  label: string;
  icon: IconName;
}[] = [
  { to: "/", label: "Overview", icon: "overview" },
  { to: "/memories", label: "Memories", icon: "memories" },
  { to: "/activity", label: "Activity", icon: "activity" },
  { to: "/ingestion", label: "Ingestion", icon: "ingestion" },
  { to: "/graph", label: "Graph", icon: "graph" },
];

const COLLAPSE_KEY = "memory-ui-sidebar";

const readCollapsed = (): boolean =>
  bestEffort("read the sidebar state", () => localStorage.getItem(COLLAPSE_KEY) === "collapsed", false);

const saveCollapsed = (v: boolean): void =>
  bestEffort("save the sidebar state", () => localStorage.setItem(COLLAPSE_KEY, v ? "collapsed" : "open"), undefined);

function NamespacePicker(): ReactElement | null {
  const names = useNamespaces();

  const { namespace } = useSearch({ from: "__root__" });

  const navigate = useNavigate();

  if (!names || names.length === 0) {
    return null;
  }

  if (names.length === 1) {
    return <span className="side__ns mono">{names[0]}</span>;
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
    <span className="side__status" role="status">
      <span className={`shell__dot shell__dot--${state}`} aria-hidden="true" />
      <span className="side__label">{label}</span>
    </span>
  );
}

function ThemeToggle(): ReactElement {
  const [theme, setTheme] = useState<Theme>(currentTheme);

  const next: Theme = theme === "dark" ? "light" : "dark";

  return (
    <button
      type="button"
      className="side__btn"
      aria-label={`Switch to ${next} mode`}
      title={`Switch to ${next} mode`}
      onClick={() => {
        applyTheme(next);
        saveTheme(next);
        setTheme(next);
      }}
    >
      <Icon name={theme === "dark" ? "sun" : "moon"} />
    </button>
  );
}

export function Shell({ children }: { children: ReactNode }): ReactElement {
  const [collapsed, setCollapsed] = useState<boolean>(readCollapsed);

  return (
    <div className="shell" data-collapsed={collapsed}>
      <aside className="side" aria-label="Primary">
        <div className="side__top" data-tauri-drag-region>
          <Link to="/" search={withNamespace} className="side__brand" aria-label="BFM, overview">
            <span className="side__mark">
              <Logo />
            </span>
            <span className="side__word side__label">BFM</span>
          </Link>
        </div>
        <div className="side__ns-row">
          <NamespacePicker />
        </div>
        <nav className="side__nav" aria-label="Sections">
          <ul className="side__links">
            {SECTIONS.map((s) => (
              <li key={s.to}>
                <Link
                  to={s.to}
                  search={withNamespace}
                  className="side__link"
                  title={s.label}
                  activeProps={{ className: "side__link side__link--active", "aria-current": "page" }}
                  activeOptions={{ exact: s.to === "/", includeSearch: false }}
                >
                  <Icon name={s.icon} />
                  <span className="side__label">{s.label}</span>
                </Link>
              </li>
            ))}
          </ul>
        </nav>
        <div className="side__foot">
          <Status />
          <div className="side__tools">
            <ThemeToggle />
            <button
              type="button"
              className="side__btn"
              aria-label={collapsed ? "Expand sidebar" : "Collapse sidebar"}
              aria-pressed={collapsed}
              title={collapsed ? "Expand sidebar" : "Collapse sidebar"}
              onClick={() => {
                saveCollapsed(!collapsed);
                setCollapsed(!collapsed);
              }}
            >
              <Icon name="sidebar" />
            </button>
          </div>
        </div>
      </aside>
      <div className="shell__drag" data-tauri-drag-region aria-hidden="true" />
      <main className="shell__main">{children}</main>
    </div>
  );
}
