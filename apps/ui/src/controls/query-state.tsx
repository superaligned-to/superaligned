import type { UseQueryResult } from "@tanstack/react-query";
import type { ReactElement, ReactNode } from "react";
import { apiErrorMessage, isApiError } from "../api/errors.ts";
import { Button } from "./button.tsx";

export type QueryStateProps<T> = {
  query: UseQueryResult<T>;
  slow?: boolean;
  children: (data: T) => ReactNode;
};

export function QueryState<T>({ query, slow, children }: QueryStateProps<T>): ReactElement {
  if (query.error && !isApiError(query.error)) {
    throw query.error;
  }

  if (query.error) {
    return (
      <div className="ui-state ui-state--error" role="alert">
        <p>{apiErrorMessage(query.error)}</p>
        <Button size="sm" variant="ghost" onClick={() => void query.refetch()}>
          Retry
        </Button>
      </div>
    );
  }

  if (query.data === undefined) {
    return (
      <div className="ui-state ui-state--loading" role="status" aria-busy="true">
        <div className="ui-skeleton" aria-hidden="true">
          <span />
          <span />
          <span />
        </div>
        <p>
          {slow ? "Reading the ingest queue and recall log. On a large store this can take a few minutes." : "Loading…"}
        </p>
      </div>
    );
  }

  return <>{children(query.data)}</>;
}
