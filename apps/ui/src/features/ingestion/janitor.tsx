import { useQuery } from "@tanstack/react-query";
import type { ReactElement } from "react";
import { useState } from "react";
import { useRequest } from "../../api/context.tsx";
import { Badge } from "../../controls/badge.tsx";
import { cx } from "../../controls/cx.ts";
import { Panel } from "../../controls/panel.tsx";
import { QueryState } from "../../controls/query-state.tsx";
import { formatStamp } from "../../format/age.ts";
import { formatCount } from "../../format/count.ts";
import type { JanitorRunEntry } from "./api.ts";
import { ingestionQueries } from "./api.ts";

const actionsOf = (run: JanitorRunEntry): number =>
  run.duplicates + run.contradictions + run.entityMerges + run.derivations + run.governanceActions;

function RunDetail({ runId }: { runId: string }): ReactElement {
  const request = useRequest();

  const run = useQuery(ingestionQueries(request, undefined).run(runId));

  return (
    <QueryState query={run}>
      {(data) =>
        data.proposal && data.proposal.actions.length > 0 ? (
          <ul className="rows rows--compact" aria-label="Proposed actions">
            {data.proposal.actions.map((a) => (
              <li key={a.id}>
                <Badge tone={a.applied ? "ok" : "neutral"}>{a.kind.replaceAll("_", " ")}</Badge>
                <span className="rows__text">{a.detail || a.reason}</span>
                <span className="muted">
                  {a.memberIds.length} memories{a.applied ? " · applied" : ""}
                </span>
              </li>
            ))}
          </ul>
        ) : null
      }
    </QueryState>
  );
}

export function JanitorRuns({ namespace }: { namespace: string | undefined }): ReactElement | null {
  const request = useRequest();

  const runs = useQuery(ingestionQueries(request, namespace).runs);

  const [open, setOpen] = useState<string | null>(null);

  if (runs.data?.length === 0) {
    return null;
  }

  return (
    <Panel title="Janitor runs" full>
      <QueryState query={runs}>
        {(list) => (
          <ul className="runs">
            {list.map((run) => (
              <li key={run.runId} className={cx("run", open === run.runId && "run--open")}>
                <button
                  type="button"
                  className="run__row"
                  aria-expanded={open === run.runId}
                  onClick={() => setOpen(open === run.runId ? null : run.runId)}
                >
                  <span>{formatStamp(run.at)}</span>
                  <Badge tone={run.applied ? "ok" : "neutral"}>{run.applied ? "applied" : "proposed"}</Badge>
                  <span className="muted">{run.trigger}</span>
                  <span className="run__counts">
                    {formatCount(actionsOf(run))} actions
                    {run.jobsLeft !== undefined ? (
                      <span className="muted"> · {formatCount(run.jobsLeft)} jobs left</span>
                    ) : null}
                  </span>
                </button>
                {open === run.runId ? <RunDetail runId={run.runId} /> : null}
              </li>
            ))}
          </ul>
        )}
      </QueryState>
    </Panel>
  );
}
