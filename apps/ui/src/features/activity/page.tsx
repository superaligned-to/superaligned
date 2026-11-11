import { useQuery } from "@tanstack/react-query";
import type { ReactElement } from "react";
import { useState } from "react";
import { useRequest } from "../../api/context.tsx";
import { BarList } from "../../charts/bar-list.tsx";
import { TrendChart } from "../../charts/trend-chart.tsx";
import { Panel } from "../../controls/panel.tsx";
import { QueryState } from "../../controls/query-state.tsx";
import { Select } from "../../controls/select.tsx";
import { Stat } from "../../controls/stat.tsx";
import { formatAge } from "../../format/age.ts";
import { formatCount } from "../../format/count.ts";
import { useNamespace } from "../../shell/namespaces.ts";
import type { Activity, ActivityWindow } from "./api.ts";
import { activityOptions, WINDOWS } from "./api.ts";
import { Recalls } from "./recalls.tsx";

export type ActivityPageProps = { namespace: string | undefined };

const short = (key: string): string => (key.length > 12 ? `${key.slice(0, 8)}…` : key);

function Summary({ data }: { data: Activity }): ReactElement {
  const labels = data.days.map((d) => d.day);

  return (
    <>
      <div className="stats">
        <Stat label="Observations" value={formatCount(data.totals.observes)} />
        <Stat label="Recalls" value={formatCount(data.totals.recalls)} />
        <Stat label="Tokens injected" value={formatCount(data.totals.packedTokens)} />
        <Stat
          label="Sessions"
          value={formatCount(data.totals.sessions)}
          hint={`${formatCount(data.totals.unlinked)} unlinked`}
        />
      </div>
      <Panel title="Observations">
        <TrendChart
          label="Observations per day"
          labels={labels}
          series={[{ label: "observed", tone: "accent", values: data.days.map((d) => d.observes) }]}
        />
      </Panel>
      <Panel title="Recalls">
        <TrendChart
          label="Recalls per day"
          labels={labels}
          series={[{ label: "recalls", tone: "ok", values: data.days.map((d) => d.recalls) }]}
        />
      </Panel>
      <Panel title="Agents">
        <BarList
          label="Recalls by agent"
          bars={data.agents.map((a) => ({
            key: a.tokenId ?? "unlinked",
            label: <span className="mono">{a.tokenId ?? "unlinked"}</span>,
            value: a.recalls,
            display: `${formatCount(a.recalls)} recalls · ${formatCount(a.sessions)} sessions`,
          }))}
        />
      </Panel>
      <Panel title="Recent sessions">
        <ul className="rows rows--compact">
          {data.sessions.map((s) => (
            <li key={s.id}>
              <span className="mono" title={s.sessionKey}>
                {short(s.sessionKey)}
              </span>
              <span className="rows__text muted">
                {formatCount(s.observes)} observed · {formatCount(s.recalls)} recalls
              </span>
              <span className="muted">{formatAge(s.lastAt)}</span>
            </li>
          ))}
        </ul>
      </Panel>
    </>
  );
}

export function ActivityPage({ namespace }: ActivityPageProps): ReactElement {
  const request = useRequest();

  const [days, setDays] = useState<ActivityWindow>("1");

  const activity = useQuery(activityOptions(request, namespace, days));

  const recallLog = useNamespace(namespace);

  return (
    <div className="page">
      <header className="page__head">
        <h1>Activity</h1>
        <Select label="Window" hideLabel value={days} options={WINDOWS} onChange={setDays} />
      </header>
      <div className="grid">
        <QueryState query={activity} slow>
          {(data) => <Summary data={data} />}
        </QueryState>
        <Panel title="Recalls injected" full>
          {recallLog ? <Recalls namespace={recallLog} /> : null}
        </Panel>
      </div>
    </div>
  );
}
