import { useInfiniteQuery } from "@tanstack/react-query";
import type { ReactElement } from "react";
import { useState } from "react";
import { useRequest } from "../../api/context.tsx";
import { apiErrorMessage } from "../../api/errors.ts";
import type { BadgeTone } from "../../controls/badge.tsx";
import { Badge } from "../../controls/badge.tsx";
import { Button } from "../../controls/button.tsx";
import { Select } from "../../controls/select.tsx";
import { formatAge } from "../../format/age.ts";
import { formatCount } from "../../format/count.ts";
import type { LogEntry, Stage } from "./api.ts";
import { ingestionQueries, STAGES, VERDICTS } from "./api.ts";

const toneOf = (entry: LogEntry): BadgeTone => {
  if (entry.error) {
    return "danger";
  }

  if (entry.verdict === "written" || entry.verdict === "kept_by_operator") {
    return "ok";
  }

  return entry.verdict ? "warn" : "neutral";
};

const summary = (entry: LogEntry): string => {
  if (entry.error) {
    return entry.error;
  }

  const text = (entry.text ?? entry.detail ?? "").replace(/\s+/g, " ").trim();

  if (text !== "") {
    return text.length > 180 ? `${text.slice(0, 180)}…` : text;
  }

  return entry.facts !== undefined ? `${entry.facts} facts extracted` : entry.role ? `${entry.role} turn` : "";
};

export function IngestLog({ namespace }: { namespace: string | undefined }): ReactElement {
  const request = useRequest();

  const [stage, setStage] = useState<Stage>("all");

  const [verdict, setVerdict] = useState<string>("all");

  const log = useInfiniteQuery(ingestionQueries(request, namespace).log(stage, verdict));

  const entries = log.data?.pages.flatMap((p) => p.items) ?? [];

  return (
    <>
      <div className="filters">
        <Select label="Stage" hideLabel value={stage} options={STAGES} onChange={setStage} />
        <Select label="Outcome" hideLabel value={verdict} options={VERDICTS} onChange={setVerdict} />
        {log.data ? <span className="muted">{formatCount(entries.length)} entries loaded</span> : null}
      </div>
      {log.error ? (
        <div className="ui-state ui-state--error" role="alert">
          <p>{apiErrorMessage(log.error)}</p>
        </div>
      ) : null}
      {log.isPending ? (
        <div className="ui-state" role="status">
          <span className="ui-state__pulse" aria-hidden="true" />
          <p>Reading the ingest log.</p>
        </div>
      ) : null}
      <ul className="rows rows--log">
        {entries.map((entry) => (
          <li key={`${entry.at}:${entry.observationId}:${entry.stage}:${entry.verdict ?? ""}`}>
            <Badge tone={toneOf(entry)}>
              {entry.verdict ? `${entry.stage} · ${entry.verdict.replaceAll("_", " ")}` : entry.stage}
            </Badge>
            <span className="rows__text">{summary(entry)}</span>
            <span className="muted">{formatAge(entry.at)}</span>
          </li>
        ))}
      </ul>
      {log.hasNextPage ? (
        <Button size="sm" variant="ghost" disabled={log.isFetchingNextPage} onClick={() => void log.fetchNextPage()}>
          {log.isFetchingNextPage ? "Loading…" : "Older entries"}
        </Button>
      ) : null}
    </>
  );
}
