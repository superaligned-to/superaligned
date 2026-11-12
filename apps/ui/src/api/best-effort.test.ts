import { describe, expect, it, vi } from "vitest";
import { bestEffort } from "./best-effort.ts";

describe("bestEffort", () => {
  it("returns the result when the work succeeds", () => {
    expect(bestEffort("read", () => 3, 0)).toBe(3);
  });

  it("returns the fallback and logs the reason when the work throws", () => {
    const debug = vi.spyOn(console, "debug").mockImplementation(() => undefined);

    expect(
      bestEffort(
        "read",
        () => {
          throw new Error("denied");
        },
        7,
      ),
    ).toBe(7);
    expect(debug).toHaveBeenCalledWith("best effort failed", "read", expect.any(Error));

    debug.mockRestore();
  });
});
