import { useQuery } from "@tanstack/react-query";
import type { ReactElement } from "react";
import { useRequest } from "../../api/context.tsx";
import { Badge } from "../../controls/badge.tsx";
import { Panel } from "../../controls/panel.tsx";
import { QueryState } from "../../controls/query-state.tsx";
import { formatAge } from "../../format/age.ts";
import { overviewQueries } from "./api.ts";

export function SystemPanel(): ReactElement {
  const request = useRequest();

  const q = overviewQueries(request, undefined);

  const alerts = useQuery(q.alerts);

  const diagnostics = useQuery(q.diagnostics);

  return (
    <Panel title="System">
      <QueryState query={alerts}>
        {({ providers, problems }) => (
          <>
            <dl className="facts">
              <dt>Extraction</dt>
              <dd>
                <span className="mono">{providers.llm.modelFast ?? "none"}</span>
                <Badge tone={providers.llm.keySet ? "ok" : "neutral"}>{providers.llm.provider ?? "unset"}</Badge>
              </dd>
              <dt>Embeddings</dt>
              <dd>
                <span className="mono">{providers.embeddings.model ?? "off"}</span>
                {providers.embeddings.dimensions ? (
                  <span className="muted">{providers.embeddings.dimensions}d</span>
                ) : null}
              </dd>
              {diagnostics.data ? (
                <>
                  <dt>Data</dt>
                  <dd>
                    <details className="disclosure">
                      <summary>Show path</summary>
                      <span className="mono">{diagnostics.data.dataDir}</span>
                    </details>
                  </dd>
                </>
              ) : null}
            </dl>
            {problems.length > 0 ? (
              <ul className="rows rows--compact" aria-label="Recent problems">
                {problems.slice(0, 4).map((p) => (
                  <li key={`${p.at}-${p.message}`}>
                    <Badge tone={p.level === "error" ? "danger" : "warn"}>{p.level}</Badge>
                    <span className="rows__text">{p.message}</span>
                    <span className="muted">{formatAge(p.at)}</span>
                  </li>
                ))}
              </ul>
            ) : null}
          </>
        )}
      </QueryState>
    </Panel>
  );
}
