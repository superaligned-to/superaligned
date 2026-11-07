import { afterEach, expect, test } from "vitest";
import { dashboard } from "../../testing/fixtures.ts";
import type { Rendered } from "../../testing/render-route.tsx";
import { byText, click, renderRoute, until } from "../../testing/render-route.tsx";

let view: Rendered | undefined;

afterEach(() => view?.unmount());

test("ingestion shows pipeline health, refusals and the ingest queue", async () => {
  view = await renderRoute("/ingestion", dashboard);

  const { host } = view;

  await until(() => host.textContent?.includes("431 facts") === true && host.textContent.includes("mid-cutover"));

  expect(host.textContent).toContain("66% of facts");
  expect(host.textContent).toContain("62%");
  expect(byText(host, ".bars li", "duplicate")?.textContent).toContain("90");
  expect(host.textContent).toContain("persist · judge");
  expect(view.calls).toContain("/v1/ingest-queue/health?windowHours=24");
});

test("filtering the ingest queue by stage reads only that stage", async () => {
  view = await renderRoute("/ingestion", dashboard);

  const { host } = view;

  await until(() => host.textContent?.includes("mid-cutover") === true);

  await click(byText(host, ".filters .ui-select__button", "All stages"));
  await click(byText(host, '[role="option"]', "Persist"));

  await until(() => view?.calls.includes("/v1/ingest-queue?stage=persist&limit=30") === true);
});

test("with no rule proposals the panel does not render", async () => {
  view = await renderRoute("/ingestion", dashboard);

  await until(() => view?.calls.some((c) => c.startsWith("/v1/rule-proposals")) === true);
  await until(() => view?.host.textContent?.includes("mid-cutover") === true);

  expect(view.host.querySelector('[aria-label="Rule proposals"]')).toBeNull();
});
