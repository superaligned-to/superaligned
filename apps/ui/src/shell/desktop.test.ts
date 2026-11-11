import { describe, expect, it } from "vitest";
import { bindDesktop, isDesktop } from "./desktop.ts";

describe("desktop shell detection", () => {
  it("is off in a browser and on with the flag or the attribute", () => {
    const el = document.createElement("html");

    expect(isDesktop("", el)).toBe(false);
    expect(isDesktop("?shell=desktop", el)).toBe(true);

    el.dataset.desktop = "";

    expect(isDesktop("", el)).toBe(true);
  });

  it("sets the attribute and tracks focus only on desktop", () => {
    const el = document.createElement("html");

    bindDesktop(window, el);

    expect(el.dataset.desktop).toBeUndefined();

    el.dataset.desktop = "";
    bindDesktop(window, el);

    expect(["focused", "blurred"]).toContain(el.dataset.focus);
  });
});
