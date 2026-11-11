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
import { formatCount, formatPercent } from "../../format/count.ts";
import { formatDuration } from "../../format/duration.ts";
import type { HealthWindow, IngestHealth } from "./api.ts";
import { HEALTH_WINDOWS, ingestionQueries } from "./api.ts";
import { RecentChanges } from "./changes.tsx";
import { IngestLog } from "./ingest-log.tsx";

export type IngestionPageProps = { namespace: string | undefined };

const tally = (counts: Readonly<Record<string, number>>) =>
  Object.entries(counts)
    .filter(([, value]) => value > 0)
    .sort((a, b) => b[1] - a[1])
    .map(([key, value]) => ({ key, label: key.replaceAll("_", " "), value }));

function Health({ data }: { data: IngestHealth }): ReactElement {
  return (
    <>
      <div className="stats">
        <Stat label="Observations" value={formatCount(data.observations)} />
        <Stat
          label="Extractions"
          value={formatCount(data.extractions)}
          hint={`${formatCount(data.factsProduced)} facts`}
        />
        <Stat label="Written" value={formatCount(data.written)} hint={`${formatPercent(data.yieldPct)} of facts`} />
        <Stat label="Duplicates" value={formatPercent(data.duplicateShare * 100)} hint="of refusals" />
        <Stat label="Stage errors" value={formatCount(data.stageErrors)} />
        <Stat label="Last write" value={data.lastWriteAt ? formatAge(data.lastWriteAt) : "never"} />
        {data.queue ? (
          <>
            <Stat
              label="Queued"
              value={formatCount(data.queue.queued + data.queue.claimed)}
              hint={
                data.queue.oldestQueuedAgeMs === null
                  ? "nothing waiting"
                  : `oldest ${formatDuration(data.queue.oldestQueuedAgeMs)}`
              }
            />
            <Stat label="Failed" value={formatCount(data.queue.failed)} hint="in the ingest queue" />
          </>
        ) : null}
      </div>
      <Panel title="Observed">
        <TrendChart
          label="Observations per day"
          labels={data.observedPerDay.map((d) => d.day)}
          series={[{ label: "observed", tone: "accent", values: data.observedPerDay.map((d) => d.observed) }]}
        />
      </Panel>
      <Panel title="Written">
        <TrendChart
          label="Memories written per day"
          labels={data.writtenPerDay.map((d) => d.day)}
          series={[{ label: "written", tone: "ok", values: data.writtenPerDay.map((d) => d.written) }]}
        />
      </Panel>
      <Panel title="Refused">
        <BarList label="Refusals by reason" bars={tally(data.rejected)} />
      </Panel>
      <Panel title="Buffer">
        <BarList label="Buffer outcomes" bars={tally(data.bufferVerdicts)} />
      </Panel>
    </>
  );
}

export function IngestionPage({ namespace }: IngestionPageProps): ReactElement {
  const request = useRequest();

  const [hours, setHours] = useState<HealthWindow>("24");

  const health = useQuery(ingestionQueries(request, namespace).health(hours));

  return (
    <div className="page">
      <header className="page__head">
        <h1>Ingestion</h1>
        <Select label="Window" hideLabel value={hours} options={HEALTH_WINDOWS} onChange={setHours} />
      </header>
      <div className="grid">
        <QueryState query={health} slow>
          {(data) => <Health data={data} />}
        </QueryState>
        <Panel title="Changes this week">
          <RecentChanges namespace={namespace} />
        </Panel>
        <Panel title="Ingest log" full>
          <IngestLog namespace={namespace} />
        </Panel>
      </div>
    </div>
  );
}
