import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import type { ReactElement } from "react";
import { useRequest } from "../../api/context.tsx";
import { BarList } from "../../charts/bar-list.tsx";
import { Badge } from "../../controls/badge.tsx";
import { Panel } from "../../controls/panel.tsx";
import { QueryState } from "../../controls/query-state.tsx";
import { formatAge } from "../../format/age.ts";
import { ingestionQueries } from "./api.ts";

export function RecentChanges({ namespace }: { namespace: string | undefined }): ReactElement {
  const request = useRequest();

  const changes = useQuery(ingestionQueries(request, namespace).changes);

  return (
    <QueryState query={changes} slow>
      {(data) => (
        <>
          <BarList
            label="Changes this week"
            bars={Object.entries(data.totals)
              .filter(([, value]) => value > 0)
              .map(([key, value]) => ({ key, label: key.replaceAll("_", " "), value }))}
          />
          <ul className="rows rows--compact" aria-label="Latest changes">
            {data.changes.map((c) => (
              <li key={`${c.kind}:${c.id}:${c.at}`}>
                <Badge tone={c.kind === "new" ? "ok" : "neutral"}>{c.label}</Badge>
                <Link to="/memories" search={(prev) => ({ ...prev, id: c.id })} className="rows__text mono">
                  {c.id}
                </Link>
                <span className="muted">{formatAge(c.at)}</span>
              </li>
            ))}
          </ul>
        </>
      )}
    </QueryState>
  );
}

export function RuleProposals({ namespace }: { namespace: string | undefined }): ReactElement | null {
  const request = useRequest();

  const proposals = useQuery(ingestionQueries(request, namespace).proposals);

  if (proposals.data?.proposals.length === 0) {
    return null;
  }

  return (
    <Panel title="Rule proposals">
      <QueryState query={proposals}>
        {(data) => (
          <ul className="rows rows--compact">
            {data.proposals.map((p) => (
              <li key={p.id}>
                <Badge>{p.state}</Badge>
                <span className="rows__text">{p.suggestedRule ?? p.targetHint ?? p.id}</span>
                <span className="muted">{p.occurrenceCount}×</span>
              </li>
            ))}
          </ul>
        )}
      </QueryState>
    </Panel>
  );
}
