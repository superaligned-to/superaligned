import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import type { ReactElement } from "react";
import { useRequest } from "../../api/context.tsx";
import { BarList } from "../../charts/bar-list.tsx";
import { Donut } from "../../charts/donut.tsx";
import { TrendChart } from "../../charts/trend-chart.tsx";
import { Badge } from "../../controls/badge.tsx";
import { Panel } from "../../controls/panel.tsx";
import { QueryState } from "../../controls/query-state.tsx";
import { Stat } from "../../controls/stat.tsx";
import { formatAge, formatStamp } from "../../format/age.ts";
import { formatBytes } from "../../format/bytes.ts";
import { formatCount, formatPercent } from "../../format/count.ts";
import type { CategoryCount, Overview } from "./api.ts";
import { overviewQueries } from "./api.ts";
import { SystemPanel } from "./system-panel.tsx";

export type OverviewPageProps = { namespace: string | undefined };

function Totals({ data }: { data: Overview }): ReactElement {
  const memories = data.memories;

  return (
    <div className="stats">
      <Stat
        label="Memories"
        value={formatCount(memories?.current ?? 0)}
        hint={memories ? `${formatCount(memories.inactive)} inactive` : undefined}
      />
      <Stat
        label="Arrived today"
        value={formatCount(data.today.arrived)}
        hint={`${formatCount(data.today.kept)} kept`}
      />
      <Stat
        label="Daily average, 7 days"
        value={formatCount(data.weekAverage.arrived)}
        hint={`${formatCount(data.weekAverage.kept)} kept`}
      />
      <Stat label="Recalled, 7 days" value={formatCount(memories?.accessedLast7Days ?? 0)} hint="distinct memories" />
      <Stat label="Subject attributed" value={formatPercent(memories?.subjectFillPct ?? 0)} />
      <Stat
        label="Storage"
        value={formatBytes(data.storage?.totalBytes ?? 0)}
        hint={data.storage ? `${formatCount(data.storage.files)} files` : undefined}
      />
    </div>
  );
}

function Arrivals({ data }: { data: Overview }): ReactElement {
  const labels = data.days.map((d) => d.day);

  return (
    <>
      <Panel title="Observed" wide>
        <TrendChart
          label="Observations arriving per day"
          labels={labels}
          series={[{ label: "observed", tone: "accent", values: data.days.map((d) => d.arrived) }]}
        />
      </Panel>
      <Panel title="Kept">
        <TrendChart
          label="Memories kept per day"
          labels={labels}
          series={[{ label: "kept", tone: "ok", values: data.days.map((d) => d.kept) }]}
        />
      </Panel>
    </>
  );
}

function Categories({ data }: { data: CategoryCount }): ReactElement {
  return (
    <div className="split">
      <Donut
        label="Memories by category"
        total={data.total}
        slices={data.groups.map((g) => ({ label: g.key, value: g.count }))}
      />
      <BarList label="Category counts" bars={data.groups.map((g) => ({ key: g.key, label: g.key, value: g.count }))} />
    </div>
  );
}

function Attention({ data }: { data: Overview }): ReactElement {
  return (
    <ul className="rows">
      {data.needsYou.map((item) => (
        <li key={item.kind}>
          <Link to="/ingestion" search={(prev) => prev} className="rows__link">
            <Badge tone="warn" dot>
              {formatCount(item.count)}
            </Badge>
            <span>{item.text}</span>
          </Link>
        </li>
      ))}
    </ul>
  );
}

function Janitor({ data, nextRun }: { data: Overview; nextRun: string | undefined }): ReactElement {
  const run = data.janitor.run;

  return (
    <dl className="facts">
      <dt>State</dt>
      <dd>
        <Badge tone={data.janitor.state === "ran" ? "ok" : "neutral"}>{data.janitor.state}</Badge>
      </dd>
      <dt>Last run</dt>
      <dd>{run ? `${formatAge(run.at)} · ${run.trigger}${run.applied ? " · applied" : " · proposed"}` : "never"}</dd>
      {run?.jobsLeft !== undefined ? (
        <>
          <dt>Jobs left</dt>
          <dd>
            {formatCount(run.jobsLeft)}
            {run.stoppedAtBudget ? <span className="muted"> · stopped at budget</span> : null}
          </dd>
        </>
      ) : null}
      <dt>Pending actions</dt>
      <dd>{formatCount(data.janitor.pendingActions ?? 0)}</dd>
      <dt>Next run</dt>
      <dd>{nextRun ? formatStamp(nextRun) : "not scheduled"}</dd>
    </dl>
  );
}

export function OverviewPage({ namespace }: OverviewPageProps): ReactElement {
  const request = useRequest();

  const q = overviewQueries(request, namespace);

  const overview = useQuery(q.overview);

  const categories = useQuery(q.categories);

  const settings = useQuery(q.settings);

  return (
    <div className="page">
      <header className="page__head">
        <h1>Overview</h1>
        {overview.data ? (
          <p className="muted">
            {overview.data.namespace} · last write{" "}
            {overview.data.lastWriteAt ? formatAge(overview.data.lastWriteAt) : "never"}
          </p>
        ) : null}
      </header>
      <QueryState query={overview}>
        {(data) => (
          <div className="grid">
            <Totals data={data} />
            <Arrivals data={data} />
            <Panel title="Categories" wide>
              <QueryState query={categories}>{(counts) => <Categories data={counts} />}</QueryState>
            </Panel>
            {data.needsYou.length > 0 ? (
              <Panel title="Needs a look">
                <Attention data={data} />
              </Panel>
            ) : null}
            <Panel title="Janitor">
              <Janitor data={data} nextRun={settings.data?.janitorClock.nextRunAt} />
            </Panel>
            <Panel title="Memory age">
              <BarList
                label="Memories by age"
                bars={(data.memories?.ageBuckets ?? []).map((b) => ({ key: b.label, label: b.label, value: b.count }))}
              />
            </Panel>
            <Panel title="Storage">
              <BarList
                label="Storage by stream"
                bars={(data.storage?.streams ?? []).map((s) => ({
                  key: s.name,
                  label: s.name,
                  value: s.bytes,
                  display: formatBytes(s.bytes),
                }))}
              />
            </Panel>
            <SystemPanel />
            {data.memories && data.memories.oldest.length > 0 ? (
              <Panel title="Least recalled, oldest first" wide>
                <ul className="rows">
                  {data.memories.oldest.map((m) => (
                    <li key={m.id}>
                      <Link to="/memories" search={(prev) => ({ ...prev, id: m.id })} className="rows__link">
                        <span className="rows__text">{m.preview}</span>
                        <span className="muted">{formatAge(m.created)}</span>
                      </Link>
                    </li>
                  ))}
                </ul>
              </Panel>
            ) : null}
          </div>
        )}
      </QueryState>
    </div>
  );
}
