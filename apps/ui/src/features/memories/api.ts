import { infiniteQueryOptions } from "@tanstack/react-query";
import { Schema } from "effect";
import { path } from "../../api/path.ts";
import { readOptions } from "../../api/read-options.ts";
import type { Request } from "../../api/request.ts";
import { runQuery } from "../../api/run-query.ts";

const Opt = <A, I>(schema: Schema.Schema<A, I>) => Schema.optionalWith(schema, { exact: true });

export const MemoryItem = Schema.Struct({
  id: Schema.String,
  title: Schema.String,
  namespace: Schema.String,
  content: Opt(Schema.String),
  category: Opt(Schema.String),
  importance: Opt(Schema.Number),
  created: Opt(Schema.String),
  entityRef: Opt(Schema.String),
});

export type MemoryItem = typeof MemoryItem.Type;

export const MemoryPage = Schema.Struct({
  total: Schema.Number,
  nextCursor: Schema.NullOr(Schema.String),
  items: Schema.Array(MemoryItem),
});

export type MemoryPage = typeof MemoryPage.Type;

export const MemoryFile = Schema.Struct({
  locator: Schema.String,
  frontmatter: Schema.Record({ key: Schema.String, value: Schema.Unknown }),
  content: Schema.String,
});

export type MemoryFile = typeof MemoryFile.Type;

const PAGE = 50;

export const memoryListOptions = (request: Request, namespace: string | undefined, search: string) =>
  infiniteQueryOptions({
    queryKey: ["memories", namespace, search],
    initialPageParam: "",
    queryFn: ({ pageParam, signal }) =>
      runQuery(
        request(MemoryPage, path("/v1/memories", { namespace, search, limit: PAGE, cursor: pageParam })),
        signal,
      ),
    getNextPageParam: (last) => last.nextCursor ?? undefined,
    staleTime: 60_000,
    retry: false,
    refetchOnWindowFocus: false,
  });

export const memoryFileOptions = (request: Request, id: string) =>
  readOptions(["memory", id], () => request(MemoryFile, `/v1/memories/${encodeURIComponent(id)}`));
