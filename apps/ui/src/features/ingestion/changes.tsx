import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import type { ReactElement } from "react";
import { useRequest } from "../../api/context.tsx";
import { BarList } from "../../charts/bar-list.tsx";
import { Badge } from "../../controls/badge.tsx";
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
            {data.items.map((c) => (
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
