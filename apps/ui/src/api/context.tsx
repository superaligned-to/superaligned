import type { ReactElement, ReactNode } from "react";
import { createContext, useContext } from "react";
import type { Request } from "./request.ts";
import { createRequest } from "./request.ts";

const RequestContext = createContext<Request>(createRequest((input, init) => globalThis.fetch(input, init)));

export type RequestProviderProps = { request: Request; children: ReactNode };

export const RequestProvider = ({ request, children }: RequestProviderProps): ReactElement => (
  <RequestContext.Provider value={request}>{children}</RequestContext.Provider>
);

export const useRequest = (): Request => useContext(RequestContext);
