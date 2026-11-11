import type { ReactElement, ReactNode } from "react";
import { createContext, useContext } from "react";
import type { Request } from "./request.ts";
import { createRequest } from "./request.ts";

const STALE_OK_HEADER = "x-memory-stale-ok";

export const withStaleOk = (init: RequestInit | undefined, secs: number): RequestInit => {
  const method = (init?.method ?? "GET").toUpperCase();
  const headers = new Headers(init?.headers);

  if (method === "GET" && !headers.has(STALE_OK_HEADER)) {
    headers.set(STALE_OK_HEADER, String(secs));
  }

  return { ...init, headers };
};

const RequestContext = createContext<Request>(
  createRequest((input, init) => globalThis.fetch(input, withStaleOk(init, 30))),
);

export type RequestProviderProps = { request: Request; children: ReactNode };

export const RequestProvider = ({ request, children }: RequestProviderProps): ReactElement => (
  <RequestContext.Provider value={request}>{children}</RequestContext.Provider>
);

export const useRequest = (): Request => useContext(RequestContext);
