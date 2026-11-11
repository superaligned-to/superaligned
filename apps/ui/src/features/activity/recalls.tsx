import { useInfiniteQuery } from "@tanstack/react-query";
import { Link } from "@tanstack/react-router";
import type { ReactElement } from "react";
import { useState } from "react";
import { useRequest } from "../../api/context.tsx";
import { apiErrorMessage } from "../../api/errors.ts";
import { Badge } from "../../controls/badge.tsx";
import { Button } from "../../controls/button.tsx";
import { cx } from "../../controls/cx.ts";
import { formatAge } from "../../format/age.ts";
import { formatCount } from "../../format/count.ts";
import { formatDuration } from "../../format/duration.ts";
import type { RecallEntry } from "./api.ts";
import { recallOptions } from "./api.ts";

const PREVIEW = 160;

const preview = (text: string | undefined): string => {
  const flat = (text ?? "").replace(/\s+/g, " ").trim();

  return flat.length > PREVIEW ? `${flat.slice(0, PREVIEW)}…` : flat;
};

function Recall({ entry, open, onToggle }: { entry: RecallEntry; open: boolean; onToggle: () => void }): ReactElement {
  return (
    <li className={cx("recall", open && "recall--open")}>
      <button type="button" className="recall__row" aria-expanded={open} onClick={onToggle}>
        <span className="recall__prompt">{preview(entry.prompt)}</span>
        <span className="recall__meta">
          <Badge tone="accent">{entry.selectedIds.length} memories</Badge>
          <span className="muted">{formatCount(entry.packedTokens)} tokens</span>
          <span className="muted">{formatDuration(entry.latencyMs)}</span>
          {entry.truncated ? <Badge tone="warn">truncated</Badge> : null}
          <span className="muted">{formatAge(entry.at)}</span>
        </span>
      </button>
      {open ? (
        <div className="recall__detail">
          <p className="muted">
            <span className="mono">{entry.tokenId}</span>
            {entry.sessionKey ? <span className="mono"> · {entry.sessionKey}</span> : null}
          </p>
          {entry.context ? <pre className="recall__context">{entry.context}</pre> : null}
          <ul className="chips" aria-label="Injected memories">
            {entry.selectedIds.map((id) => (
              <li key={id}>
                <Link to="/memories" search={(prev) => ({ ...prev, id })} className="chip mono">
                  {id}
                </Link>
              </li>
            ))}
          </ul>
        </div>
      ) : null}
    </li>
  );
}

export function Recalls({ namespace }: { namespace: string }): ReactElement {
  const request = useRequest();

  const recallLog = useInfiniteQuery(recallOptions(request, namespace));

  const [open, setOpen] = useState<string | null>(null);

  const entries = recallLog.data?.pages.flatMap((p) => p.items) ?? [];

  if (recallLog.error) {
    return (
      <div className="ui-state ui-state--error" role="alert">
        <p>{apiErrorMessage(recallLog.error)}</p>
      </div>
    );
  }

  if (recallLog.isPending) {
    return (
      <div className="ui-state" role="status">
        <span className="ui-state__pulse" aria-hidden="true" />
        <p>Loading…</p>
      </div>
    );
  }

  return (
    <>
      <ul className="recalls">
        {entries.map((entry) => {
          const key = `${entry.at}:${entry.seq}:${entry.tokenId}`;

          return (
            <Recall key={key} entry={entry} open={open === key} onToggle={() => setOpen(open === key ? null : key)} />
          );
        })}
      </ul>
      {recallLog.hasNextPage ? (
        <Button
          size="sm"
          variant="ghost"
          disabled={recallLog.isFetchingNextPage}
          onClick={() => void recallLog.fetchNextPage()}
        >
          {recallLog.isFetchingNextPage ? "Loading…" : "Older recalls"}
        </Button>
      ) : null}
    </>
  );
}
