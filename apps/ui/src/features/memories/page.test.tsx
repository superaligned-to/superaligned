import { act } from "react";
import { afterEach, expect, test } from "vitest";
import { dashboard } from "../../testing/fixtures.ts";
import type { Rendered } from "../../testing/render-route.tsx";
import { click, renderRoute, until } from "../../testing/render-route.tsx";

let view: Rendered | undefined;

afterEach(() => view?.unmount());

test("selecting a memory reads it and shows its frontmatter", async () => {
  view = await renderRoute("/memories", dashboard);

  const { host } = view;

  await until(() => host.querySelector(".memory-row") !== null);

  expect(host.textContent).toContain("26,356 current");
  expect(host.querySelector('[aria-label="Selected memory"]')).toBeNull();

  await click(host.querySelector(".memory-row"));

  await until(() => host.textContent?.includes("postgres:4fd9a4d1") === true);

  expect(view.calls).toContain("/v1/memories/mem-5a41725e5b4169b3ab966abd");
  expect(host.textContent).toContain('["plasma"]');
});

test("a memory id in the address opens it directly", async () => {
  view = await renderRoute("/memories?id=mem-5a41725e5b4169b3ab966abd", dashboard);

  await until(() => view?.host.textContent?.includes("postgres:4fd9a4d1") === true);
});

test("typing a search waits for the user to pause before reading", async () => {
  view = await renderRoute("/memories", dashboard);

  const { host } = view;

  await until(() => host.querySelector(".memory-row") !== null);

  const input = host.querySelector("input");

  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set;

  for (const text of ["p", "pl", "pla"]) {
    await act(async () => {
      setter?.call(input, text);
      input?.dispatchEvent(new Event("input", { bubbles: true }));
    });
  }

  await until(() => view?.calls.some((c) => c.includes("search=pla")) === true);

  expect(view.calls.filter((c) => c.includes("search=p&") || c.includes("search=pl&"))).toEqual([]);
});

test("more pages load from the server cursor", async () => {
  view = await renderRoute("/memories", dashboard);

  const { host } = view;

  await until(() => host.querySelector(".memory-row") !== null);

  await click([...host.querySelectorAll("button")].find((b) => b.textContent === "Load more"));

  await until(() => view?.calls.some((c) => c.includes("cursor=c2")) === true);
});
