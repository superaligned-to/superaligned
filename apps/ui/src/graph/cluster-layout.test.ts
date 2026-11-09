import { describe, expect, it } from "vitest";
import { CATS, catIndex } from "./cluster-layout.ts";

describe("the category colour index", () => {
  it("keeps each built-in category on its own palette slot", () => {
    for (const [i, name] of CATS.entries()) {
      expect(catIndex(name)).toBe(i);
    }
  });

  it("gives a custom category a stable slot inside the palette", () => {
    const first = catIndex("fix_pattern");

    expect(catIndex("fix_pattern")).toBe(first);
    expect(first).toBeGreaterThanOrEqual(0);
    expect(first).toBeLessThan(CATS.length);
  });

  it("can tell custom categories apart", () => {
    const slots = new Set(["fix_pattern", "gotcha", "assumption", "finding", "policy"].map(catIndex));

    expect(slots.size).toBeGreaterThan(1);
  });

  it("puts a missing or empty category on the last slot", () => {
    expect(catIndex(undefined)).toBe(CATS.length - 1);
    expect(catIndex("")).toBe(CATS.length - 1);
  });
});
