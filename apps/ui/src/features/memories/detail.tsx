import { useQuery } from "@tanstack/react-query";
import type { ReactElement } from "react";
import { useRequest } from "../../api/context.tsx";
import { QueryState } from "../../controls/query-state.tsx";
import { memoryFileOptions } from "./api.ts";

const show = (value: unknown): string => (typeof value === "string" ? value : JSON.stringify(value));

const IDENTIFIERS = new Set([
  "id",
  "contentHash",
  "threadId",
  "supersedes",
  "supersededBy",
  "sessionKey",
  "observationId",
]);

export function MemoryDetail({ id }: { id: string }): ReactElement {
  const request = useRequest();

  const file = useQuery(memoryFileOptions(request, id));

  return (
    <article className="memory-detail" aria-label="Memory detail">
      <QueryState query={file}>
        {(data) => (
          <>
            <p className="memory-detail__content">{data.content}</p>
            <dl className="facts">
              {Object.entries(data.frontmatter).map(([key, value]) => (
                <div key={key} className="facts__row">
                  <dt>{key}</dt>
                  <dd className={IDENTIFIERS.has(key) ? "mono" : undefined}>{show(value)}</dd>
                </div>
              ))}
              <div className="facts__row">
                <dt>locator</dt>
                <dd className="mono">{data.locator}</dd>
              </div>
            </dl>
          </>
        )}
      </QueryState>
    </article>
  );
}
