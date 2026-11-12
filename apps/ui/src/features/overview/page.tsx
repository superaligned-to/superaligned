import { useQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import type { ReactElement } from "react";
import { useRequest } from "../../api/context.tsx";
import { BarList } from "../../charts/bar-list.tsx";
import { Donut } from "../../charts/donut.tsx";
import { Sparkline } from "../../charts/sparkline.tsx";
import { TrendChart } from "../../charts/trend-chart.tsx";
import { Badge } from "../../controls/badge.tsx";
import { Panel } from "../../controls/panel.tsx";
import { QueryState } from "../../controls/query-state.tsx";
import { NoData, Stat } from "../../controls/stat.tsx";
import { formatAge } from "../../format/age.ts";
import { formatBytes } from "../../format/bytes.ts";
import { formatCount } from "../../format/count.ts";
import { useNamespace } from "../../shell/namespaces.ts";
import { recentRecallsOptions } from "../activity/index.ts";
import type { CategoryCount, Overview } from "./api.ts";
import { overviewQueries } from "./api.ts";
import { keepRate, percent, recallStats, signedPercent, versusAverage } from "./derive.ts";
import { Onboarding } from "./onboarding.tsx";
import { SystemPanel } from "./system-panel.tsx";

export type OverviewPageProps = { namespace: string | undefined };

function Totals({ data }: { data: Overview }): ReactElement {
  const memories = data.memories;

  const arrived = data.days.map((d) => d.arrived);

  const kept = data.days.map((d) => d.kept);

  return (
    <div className="stats">
      <Stat
        label="Memories"
        value={memories ? formatCount(memories.current) : <NoData />}
        hint={memories ? `${formatCount(memories.inactive)} inactive` : undefined}
        spark={<Sparkline values={kept} label="Memories kept per day" />}
      />
      <Stat
        label="Arrived today"
        value={formatCount(data.today.arrived)}
        hint={`${formatCount(data.today.kept)} kept, ${formatCount(data.weekAverage.arrived)}/day avg`}
        spark={<Sparkline values={arrived} label="Observations per day" />}
      />
      <Stat
        label="Recalled, 7 days"
        value={memories ? formatCount(memories.accessedLast7Days) : <NoData />}
        hint="distinct memories"
      />
      <Stat
        label="Storage"
        value={data.storage ? formatBytes(data.storage.totalBytes) : <NoData />}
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
            <Badge tone="warn">{formatCount(item.count)}</Badge>
            <span>{item.text}</span>
          </Link>
        </li>
      ))}
    </ul>
  );
}

function useRecent(namespace: string | undefined) {
  const req = useRequest();

  const ns = useNamespace(namespace) ?? "";

  return useQuery({ ...recentRecallsOptions(req, ns), enabled: ns !== "", refetchInterval: 15_000 });
}

function Pulse({ data, namespace }: { data: Overview; namespace: string | undefined }): ReactElement {
  const recent = useRecent(namespace);

  const stats = recallStats(recent.data?.items ?? []);

  const rate = keepRate(data.days);

  const vs = versusAverage(data.today.arrived, data.weekAverage.arrived);

  return (
    <div className="stats">
      <Stat
        label="Kept, 7 days"
        value={rate === null ? <NoData /> : percent(rate)}
        hint={`${formatCount(data.days.reduce((a, d) => a + d.kept, 0))} of ${formatCount(data.days.reduce((a, d) => a + d.arrived, 0))} observed`}
      />
      <Stat
        label="Today vs average"
        value={
          vs === null ? (
            <NoData />
          ) : (
            <span className={`ui-stat__delta ui-stat__delta--${vs >= 0 ? "up" : "down"}`}>{signedPercent(vs)}</span>
          )
        }
        hint="observations"
      />
      <Stat
        label="Recalls used"
        value={stats.n === 0 ? <NoData /> : percent(stats.hitRate)}
        hint={`last ${formatCount(stats.n)} recalls`}
      />
      <Stat
        label="Recall latency"
        value={stats.medianMs === null ? <NoData /> : `${formatCount(Math.round(stats.medianMs))} ms`}
        hint={`median, ${formatCount(Math.round(stats.avgTokens))} tokens avg`}
      />
    </div>
  );
}

function RecentRecalls({ namespace }: { namespace: string | undefined }): ReactElement {
  const q = useRecent(namespace);

  if (q.isError) {
    return (
      <p className="muted" role="alert">
        Recalls did not load.
      </p>
    );
  }

  if (q.isPending) {
    return (
      <p className="muted" role="status">
        Loading
      </p>
    );
  }

  const items = q.data.items.slice(0, 6);

  if (items.length === 0) {
    return <p className="muted">No recalls</p>;
  }

  return (
    <ul className="rows">
      {items.map((r) => (
        <li key={`${r.at}-${r.seq}`}>
          <Link to="/activity" search={(prev) => prev} className="rows__link">
            <span className="rows__text">{r.prompt ?? "(no prompt recorded)"}</span>
            <Badge tone={r.selectedIds.length > 0 ? "ok" : "neutral"}>{r.selectedIds.length} used</Badge>
            <span className="muted">{formatAge(r.at)}</span>
          </Link>
        </li>
      ))}
    </ul>
  );
}

export function OverviewPage({ namespace }: OverviewPageProps): ReactElement {
  const request = useRequest();

  const q = overviewQueries(request, namespace);

  const overview = useQuery(q.overview);

  const categories = useQuery(q.categories);

  const alerts = useQuery(q.alerts);

  return (
    <div className="page">
      <header className="page__head page__hero">
        <div>
          <h1>Overview</h1>
          {overview.data ? (
            <p className="muted">
              {overview.data.namespace}, last write{" "}
              {overview.data.lastWriteAt ? formatAge(overview.data.lastWriteAt) : "never"}
            </p>
          ) : null}
        </div>
      </header>
      <QueryState query={overview} shape="grid">
        {(data) => (
          <>
            <Onboarding data={data} alerts={alerts.data} />
            <div className="grid">
              <Totals data={data} />
              <Pulse data={data} namespace={namespace} />
              <Arrivals data={data} />
              <Panel title="Recent recalls" wide>
                <RecentRecalls namespace={namespace} />
              </Panel>
              {data.needsYou.length > 0 ? (
                <Panel title="Needs a look">
                  <Attention data={data} />
                </Panel>
              ) : null}
              <Panel title="Categories" wide>
                <QueryState query={categories}>{(counts) => <Categories data={counts} />}</QueryState>
              </Panel>
              <SystemPanel />
              <Panel title="Memory age">
                <BarList
                  label="Memories by age"
                  bars={(data.memories?.ageBuckets ?? []).map((b) => ({
                    key: b.label,
                    label: b.label,
                    value: b.count,
                  }))}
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
          </>
        )}
      </QueryState>
    </div>
  );
}
