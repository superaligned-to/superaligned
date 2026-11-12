import type { UseQueryResult } from "@tanstack/react-query";
import type { ReactElement, ReactNode } from "react";
import { apiErrorMessage, isApiError } from "../api/errors.ts";
import { Button } from "./button.tsx";

export type QueryStateProps<T> = {
  query: UseQueryResult<T>;
  slow?: boolean;
  shape?: "lines" | "grid";
  children: (data: T) => ReactNode;
};

const STAT_SLOTS = [0, 1, 2, 3] as const;

const PANEL_SLOTS = [0, 1, 2] as const;

function GridSkeleton(): ReactElement {
  return (
    <div className="ui-skeleton-grid" aria-hidden="true">
      <div className="stats">
        {STAT_SLOTS.map((i) => (
          <div key={i} className="ui-stat">
            <span className="ui-skeleton-bar ui-skeleton-bar--label" />
            <span className="ui-skeleton-bar ui-skeleton-bar--value" />
            <span className="ui-skeleton-bar ui-skeleton-bar--hint" />
          </div>
        ))}
      </div>
      <div className="grid">
        {PANEL_SLOTS.map((i) => (
          <div key={i} className={`ui-panel${i === 0 ? " ui-panel--wide" : ""}`}>
            <div className="ui-panel__head">
              <span className="ui-skeleton-bar ui-skeleton-bar--label" />
            </div>
            <div className="ui-panel__body">
              <span className="ui-skeleton-bar ui-skeleton-bar--plot" />
            </div>
          </div>
        ))}
      </div>
    </div>
  );
}

export function Loading({ slow = false, shape = "lines" }: { slow?: boolean; shape?: "lines" | "grid" }): ReactElement {
  return (
    <div className="ui-state ui-state--loading" role="status" aria-busy="true">
      {shape === "grid" ? (
        <GridSkeleton />
      ) : (
        <div className="ui-skeleton" aria-hidden="true">
          <span />
          <span />
          <span />
        </div>
      )}
      <p>{slow ? "Reading the ingest log and recall log. On a large store this can take a few minutes." : "Loading"}</p>
    </div>
  );
}

export function Failure({ error, retry }: { error: unknown; retry: () => void }): ReactElement {
  return (
    <div className="ui-state ui-state--error" role="alert">
      <p>{apiErrorMessage(error)}</p>
      <Button size="sm" variant="ghost" onClick={retry}>
        Retry
      </Button>
    </div>
  );
}

export function QueryState<T>({ query, slow = false, shape = "lines", children }: QueryStateProps<T>): ReactElement {
  if (query.error && !isApiError(query.error)) {
    throw query.error;
  }

  if (query.error) {
    return <Failure error={query.error} retry={() => void query.refetch()} />;
  }

  if (query.data === undefined) {
    return <Loading slow={slow} shape={shape} />;
  }

  return <>{children(query.data)}</>;
}
