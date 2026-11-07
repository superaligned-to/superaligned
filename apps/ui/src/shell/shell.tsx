import { Link, useNavigate, useSearch } from "@tanstack/react-router";
import type { ReactElement, ReactNode } from "react";
import { Select } from "../controls/select.tsx";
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

export function Shell({ children }: { children: ReactNode }): ReactElement {
  return (
    <div className="shell">
      <nav className="shell__nav" aria-label="Sections">
        <span className="shell__brand">
          memory <span className="muted">read-only</span>
        </span>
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
        <NamespacePicker />
      </nav>
      <main className="shell__main">{children}</main>
    </div>
  );
}
