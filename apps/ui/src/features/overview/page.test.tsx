import { afterEach, expect, test } from "vitest";
import { dashboard, overview } from "../../testing/fixtures.ts";
import type { Rendered } from "../../testing/render-route.tsx";
import { renderRoute, until } from "../../testing/render-route.tsx";

let view: Rendered | undefined;

afterEach(() => view?.unmount());

test("the overview shows memory totals, categories and attention items", async () => {
  view = await renderRoute("/", dashboard);

  const { host } = view;

  await until(
    () =>
      host.textContent?.includes("26,356") === true &&
      host.textContent.includes("fact") &&
      host.textContent.includes("deepseek-v4.1-flash"),
  );

  expect(host.textContent).toContain("3,025");
  expect(host.textContent).toContain("143 facts refused today");
  expect(host.textContent).toContain("deepseek-v4.1-flash");
  expect(host.querySelector('[aria-label="Memories by category"]')).not.toBeNull();
  expect(view.calls).toContain("/v1/memories/counts?groupBy=category");
});

test("the overview offers no write or admin controls", async () => {
  view = await renderRoute("/", dashboard);

  await until(() => view?.host.textContent?.includes("26,356") === true);

  const labels = [...(view.host.querySelectorAll("button") ?? [])].map((b) => b.textContent ?? "");

  expect(labels.filter((l) => /forget|apply|purge|save|delete|restore|confirm|maintain/i.test(l))).toEqual([]);
});

test("an empty attention list renders no panel at all", async () => {
  view = await renderRoute("/", { ...dashboard, "/v1/overview": { ...overview, needsYou: [] } });

  await until(() => view?.host.textContent?.includes("26,356") === true);

  expect(view.host.querySelector('[aria-label="Needs a look"]')).toBeNull();
});

test("a namespace in the address is sent with every overview read", async () => {
  view = await renderRoute("/?namespace=team", dashboard);

  await until(() => view?.host.textContent?.includes("26,356") === true);

  expect(view.calls).toContain("/v1/overview?namespace=team");
  expect(view.calls).toContain("/v1/memories/counts?groupBy=category&namespace=team");
});

test("a store that reports no totals shows No data, never a zero", async () => {
  const { memories: _m, storage: _s, ...bare } = overview;

  view = await renderRoute("/", { ...dashboard, "/v1/overview": bare });

  await until(() => view?.host.textContent?.includes("No data") === true);

  const stats = [...view.host.querySelectorAll(".ui-stat")].map((el) => el.textContent ?? "");

  expect(stats.find((t) => t.startsWith("Memories"))).toContain("No data");
  expect(stats.find((t) => t.startsWith("Storage"))).toContain("No data");
});

test("recent recalls say so when the read fails instead of claiming there are none", async () => {
  const { "/v1/recalls": _r, ...rest } = dashboard;

  view = await renderRoute("/", rest);

  await until(() => view?.host.textContent?.includes("Recalls did not load") === true);

  expect(view.host.textContent).not.toContain("No recalls");
});
