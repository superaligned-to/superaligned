import { afterEach, expect, test } from "vitest";
import { dashboard } from "../../testing/fixtures.ts";
import type { Rendered } from "../../testing/render-route.tsx";
import { byText, click, renderRoute, until } from "../../testing/render-route.tsx";

let view: Rendered | undefined;

afterEach(() => view?.unmount());

test("activity shows totals, sessions and agents for the window", async () => {
  view = await renderRoute("/activity", dashboard);

  const { host } = view;

  await until(() => host.textContent?.includes("45,541") === true);

  expect(host.textContent).toContain("2,211");
  expect(host.textContent).toContain("22 unlinked");
  expect(host.textContent).toContain("bf16ab68…");
  expect(view.calls.some((c) => c.startsWith("/v1/activity?since="))).toBe(true);
});

test("a recall opens to show what was injected and links each memory", async () => {
  view = await renderRoute("/activity", dashboard);

  const { host } = view;

  await until(() => byText(host, ".recall__row", "Which datastore") !== undefined);

  expect(view.calls).toContain("/v1/recall-journal?namespace=team&limit=25");

  await click(byText(host, ".recall__row", "Which datastore"));

  expect(host.querySelector(".recall__context")?.textContent).toBe("Use PostgreSQL for the project datastore.");
  expect(host.querySelector(".chips a")?.getAttribute("href")).toContain("id=mem-1138bea1b5431dd17035f9bf");
});

test("choosing a wider window reads activity again from further back", async () => {
  view = await renderRoute("/activity", dashboard);

  const { host } = view;

  await until(() => host.textContent?.includes("45,541") === true);

  await click(host.querySelector(".page__head .ui-select__button"));
  await click(byText(host, '[role="option"]', "Last 30 days"));

  await until(() => (view?.calls.filter((c) => c.startsWith("/v1/activity")).length ?? 0) === 2);

  const since = (call: string | undefined): number =>
    Date.parse(new URLSearchParams(call?.split("?")[1]).get("since") ?? "");

  const reads = view.calls.filter((c) => c.startsWith("/v1/activity"));

  const days = (since(reads[0]) - since(reads[1])) / 86_400_000;

  expect(Math.round(days)).toBe(23);
});
