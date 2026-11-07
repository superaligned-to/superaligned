import { useQuery } from "@tanstack/react-query";
import { Schema } from "effect";
import { useRequest } from "../api/context.tsx";
import { readOptions } from "../api/read-options.ts";

const Namespaces = Schema.Struct({ items: Schema.Array(Schema.String) });

export function useNamespaces(): readonly string[] | undefined {
  const request = useRequest();

  return useQuery(readOptions(["namespaces"], () => request(Namespaces, "/v1/namespaces?limit=100"))).data?.items;
}

export function useNamespace(selected: string | undefined): string | undefined {
  const names = useNamespaces();

  return selected ?? names?.[0];
}
