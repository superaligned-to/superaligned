import { QueryClient, QueryClientProvider } from "@tanstack/react-query";
import { createMemoryHistory, RouterProvider } from "@tanstack/react-router";
import { act } from "react";
import type { Root } from "react-dom/client";
import { createRoot } from "react-dom/client";
import { RequestProvider } from "../api/context.tsx";
import { createRequest } from "../api/request.ts";
import { createAppRouter } from "../router.ts";

export type Responses = Record<string, unknown>;

export type Rendered = {
  host: HTMLElement;
  calls: string[];
  unmount: () => void;
};

const urlOf = (input: RequestInfo | URL): URL =>
  new URL(typeof input === "string" ? input : input instanceof URL ? input.href : input.url, "http://memory-ui.test");

export async function renderRoute(url: string, responses: Responses): Promise<Rendered> {
  Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

  const calls: string[] = [];

  const fetchPort: typeof fetch = async (input) => {
    const target = urlOf(input);

    calls.push(`${target.pathname}${target.search}`);

    const body = responses[target.pathname];

    return body === undefined
      ? new Response(JSON.stringify({ error: { code: "not_found", message: `no fixture for ${target.pathname}` } }), {
          status: 404,
        })
      : new Response(JSON.stringify(body), { status: 200, headers: { "content-type": "application/json" } });
  };

  const host = document.createElement("div");

  document.body.append(host);

  const router = createAppRouter(createMemoryHistory({ initialEntries: [url] }));

  const client = new QueryClient({ defaultOptions: { queries: { retry: false } } });

  let root: Root | undefined;

  await act(async () => {
    root = createRoot(host);
    root.render(
      <RequestProvider request={createRequest(fetchPort)}>
        <QueryClientProvider client={client}>
          <RouterProvider router={router} />
        </QueryClientProvider>
      </RequestProvider>,
    );
  });

  return {
    host,
    calls,
    unmount: () => {
      act(() => root?.unmount());
      host.remove();
    },
  };
}

export async function until(check: () => boolean, ms = 2000): Promise<void> {
  const deadline = Date.now() + ms;

  while (!check()) {
    if (Date.now() > deadline) {
      throw new Error("condition not met in time");
    }

    await act(async () => {
      await new Promise((done) => setTimeout(done, 20));
    });
  }
}

export async function click(element: Element | null | undefined): Promise<void> {
  if (!(element instanceof HTMLElement)) {
    throw new Error("nothing to click");
  }

  await act(async () => {
    element.click();
  });
}

export const byText = (host: HTMLElement, selector: string, text: string): HTMLElement | undefined =>
  [...host.querySelectorAll<HTMLElement>(selector)].find((node) => node.textContent?.includes(text));
