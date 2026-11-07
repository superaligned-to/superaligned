import { afterEach, expect, test } from "vitest";
import { dashboard, overview } from "../../testing/fixtures.ts";
import type { Rendered } from "../../testing/render-route.tsx";
import { renderRoute, until } from "../../testing/render-route.tsx";

let view: Rendered | undefined;

afterEach(() => view?.unmount());

test("the overview shows memory totals, categories, attention items and the janitor", async () => {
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
  expect(host.textContent).toContain("25,524");
  expect(host.textContent).toContain("deepseek-v4.1-flash");
  expect(host.querySelector('[aria-label="Memories by category"]')).not.toBeNull();
  expect(view.calls).toContain("/v1/count?groupBy=category");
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
  expect(view.calls).toContain("/v1/count?groupBy=category&namespace=team");
});
