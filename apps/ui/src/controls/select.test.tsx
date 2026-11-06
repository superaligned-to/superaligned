import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, expect, test } from "vitest";
import { Select } from "./select.tsx";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

const host = document.createElement("div");

document.body.append(host);

const root = createRoot(host);

afterEach(() => {
  act(() => root.render(null));
});

const OPTIONS = [
  { value: "a", label: "Alpha" },
  { value: "b", label: "Beta" },
  { value: "c", label: "Gamma" },
] as const;

const key = (target: Element | null, name: string): void => {
  act(() => {
    target?.dispatchEvent(new KeyboardEvent("keydown", { key: name, bubbles: true }));
  });
};

test("a select opens as a listbox and reports the chosen option", () => {
  const seen: string[] = [];

  act(() => root.render(<Select label="Letter" value="a" options={OPTIONS} onChange={(v) => seen.push(v)} />));

  const button = host.querySelector("button");

  expect(button?.getAttribute("aria-haspopup")).toBe("listbox");
  expect(button?.textContent).toContain("Alpha");

  act(() => button?.click());

  const options = [...host.querySelectorAll('[role="option"]')];

  expect(options.map((o) => o.getAttribute("aria-selected"))).toEqual(["true", "false", "false"]);

  const gamma = options[2];

  expect(gamma).toBeInstanceOf(HTMLElement);

  if (gamma instanceof HTMLElement) {
    act(() => gamma.click());
  }

  expect(seen).toEqual(["c"]);
  expect(host.querySelector('[role="listbox"]')).toBeNull();
});

test("keyboard moves through options, Enter chooses and Escape closes", () => {
  const seen: string[] = [];

  act(() => root.render(<Select label="Letter" value="a" options={OPTIONS} onChange={(v) => seen.push(v)} />));

  key(host.querySelector("button"), "ArrowDown");

  const list = host.querySelector('[role="listbox"]');

  key(list, "ArrowDown");
  key(list, "ArrowDown");
  key(list, "ArrowDown");

  expect(list?.getAttribute("aria-activedescendant")).toMatch(/-2$/);

  key(list, "Enter");

  expect(seen).toEqual(["c"]);

  key(host.querySelector("button"), "ArrowDown");
  key(host.querySelector('[role="listbox"]'), "Escape");

  expect(host.querySelector('[role="listbox"]')).toBeNull();
  expect(seen).toEqual(["c"]);
});
