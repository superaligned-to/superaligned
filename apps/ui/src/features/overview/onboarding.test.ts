import { expect, test } from "vitest";
import { alerts, overview } from "../../testing/fixtures.ts";
import { steps } from "./onboarding.tsx";

const keyed = (keySet: boolean) => ({ ...alerts, providers: { ...alerts.providers, llm: { keySet } } });

const done = (ov: Parameters<typeof steps>[0], a: Parameters<typeof steps>[1]): string[] =>
  steps(ov, a)
    .filter((s) => s.done)
    .map((s) => s.id);

test("a fresh install has only the server step done", () => {
  const { memories: _m, ...rest } = overview;

  const fresh = { ...rest, days: overview.days.map((d) => ({ ...d, arrived: 0, kept: 0 })) };

  expect(done(fresh, keyed(false))).toEqual(["server"]);
});

test("a model key completes the model step", () => {
  expect(done(overview, keyed(true))).toContain("model");
  expect(done(overview, keyed(false))).not.toContain("model");
});

test("observations and memories complete the harness and memory steps", () => {
  expect(done(overview, keyed(true))).toEqual(expect.arrayContaining(["harness", "memory"]));
});
