import { describe, expect, it } from "vitest";
import { withStaleOk } from "./context.tsx";

describe("withStaleOk", () => {
  it("marks reads and leaves writes and explicit values alone", () => {
    expect(new Headers(withStaleOk(undefined, 30).headers).get("x-bfm-stale-ok")).toBe("30");
    expect(new Headers(withStaleOk({ method: "POST" }, 30).headers).has("x-bfm-stale-ok")).toBe(false);
    expect(new Headers(withStaleOk({ headers: { "x-bfm-stale-ok": "5" } }, 30).headers).get("x-bfm-stale-ok")).toBe(
      "5",
    );
  });
});
