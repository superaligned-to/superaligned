import { expect, test } from "vitest";
import { shares } from "./donut.tsx";

test("a donut colours the three largest shares and folds the rest into other", () => {
  const parts = shares([
    { label: "fact", value: 13529 },
    { label: "decision", value: 5701 },
    { label: "procedure", value: 3834 },
    { label: "principle", value: 1692 },
    { label: "skill", value: 4 },
    { label: "empty", value: 0 },
  ]);

  expect(parts.map((p) => [p.label, p.tone])).toEqual([
    ["fact", "accent"],
    ["decision", "ok"],
    ["procedure", "soft"],
    ["other", "rest"],
  ]);
  expect(parts.at(-1)?.value).toBe(1696);
});
