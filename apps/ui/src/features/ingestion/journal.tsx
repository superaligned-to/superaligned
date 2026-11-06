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
import type { JournalEntry, Stage } from "./api.ts";
import { ingestionQueries, STAGES, VERDICTS } from "./api.ts";

const toneOf = (entry: JournalEntry): BadgeTone => {
  if (entry.error) {
    return "danger";
  }

  if (entry.verdict === "written" || entry.verdict === "kept_by_operator") {
    return "ok";
  }

  return entry.verdict ? "warn" : "neutral";
};

const summary = (entry: JournalEntry): string => {
  if (entry.error) {
    return entry.error;
  }

  const text = (entry.text ?? entry.detail ?? "").replace(/\s+/g, " ").trim();

  if (text !== "") {
    return text.length > 180 ? `${text.slice(0, 180)}…` : text;
  }

  return entry.facts !== undefined ? `${entry.facts} facts extracted` : entry.role ? `${entry.role} turn` : "";
};

export function IngestJournal({ namespace }: { namespace: string | undefined }): ReactElement {
  const request = useRequest();

  const [stage, setStage] = useState<Stage>("all");

  const [verdict, setVerdict] = useState<string>("all");

  const journal = useInfiniteQuery(ingestionQueries(request, namespace).journal(stage, verdict));

  const entries = journal.data?.pages.flatMap((p) => p.entries) ?? [];

  return (
    <>
      <div className="filters">
        <Select label="Stage" hideLabel value={stage} options={STAGES} onChange={setStage} />
        <Select label="Outcome" hideLabel value={verdict} options={VERDICTS} onChange={setVerdict} />
        {journal.data?.pages[0] ? (
          <span className="muted">{formatCount(journal.data.pages[0].total)} entries</span>
        ) : null}
      </div>
      {journal.error ? (
        <div className="ui-state ui-state--error" role="alert">
          <p>{apiErrorMessage(journal.error)}</p>
        </div>
      ) : null}
      {journal.isPending ? (
        <div className="ui-state" role="status">
          <span className="ui-state__pulse" aria-hidden="true" />
          <p>Reading the ingest journal. On a large store this can take a few minutes.</p>
        </div>
      ) : null}
      <ul className="rows rows--journal">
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
      {journal.hasNextPage ? (
        <Button
          size="sm"
          variant="ghost"
          disabled={journal.isFetchingNextPage}
          onClick={() => void journal.fetchNextPage()}
        >
          {journal.isFetchingNextPage ? "Loading…" : "Older entries"}
        </Button>
      ) : null}
    </>
  );
}
