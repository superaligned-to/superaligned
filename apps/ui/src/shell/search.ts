export type RootSearch = { namespace?: string };

export type MemoriesSearch = { id?: string };

export const text = (value: unknown): string | undefined =>
  typeof value === "string" && value.trim() !== "" ? value : undefined;

export function rootSearch(search: Record<string, unknown>): RootSearch {
  const namespace = text(search.namespace);

  return namespace === undefined ? {} : { namespace };
}

export function memoriesSearch(search: Record<string, unknown>): MemoriesSearch {
  const id = text(search.id);

  return id === undefined ? {} : { id };
}

export const withNamespace = (prev: RootSearch): RootSearch =>
  prev.namespace === undefined ? {} : { namespace: prev.namespace };
