import { expect, test } from "vitest";
import { arcPath, areaPath, curvePath, niceMax } from "./curve.ts";

const ys = (d: string): number[] => [...d.matchAll(/-?\d+(?:\.\d+)?,(-?\d+(?:\.\d+)?)/g)].map((m) => Number(m[1]));

test("a monotone curve never overshoots its samples", () => {
  const d = curvePath([
    { x: 0, y: 100 },
    { x: 10, y: 0 },
    { x: 20, y: 0 },
    { x: 30, y: 100 },
  ]);

  for (const y of ys(d)) {
    expect(y).toBeGreaterThanOrEqual(0);
    expect(y).toBeLessThanOrEqual(100);
  }
});

test("empty and single-point curves are well formed", () => {
  expect(curvePath([])).toBe("");
  expect(curvePath([{ x: 1, y: 2 }])).toBe("M1,2");
  expect(areaPath([], 10)).toBe("");
});

test("an area closes down to its baseline", () => {
  expect(
    areaPath(
      [
        { x: 0, y: 5 },
        { x: 10, y: 1 },
      ],
      20,
    ),
  ).toMatch(/L10,20 L0,20 Z$/);
});

test("axis ceilings round up to 1, 2 or 5 times a power of ten", () => {
  expect(niceMax(0)).toBe(1);
  expect(niceMax(7)).toBe(10);
  expect(niceMax(130)).toBe(200);
  expect(niceMax(75909)).toBe(100000);
});

test("a full ring draws as two valid halves", () => {
  expect(arcPath(50, 50, 30, 40, 0, Math.PI * 2).match(/M/g)).toHaveLength(2);
});
