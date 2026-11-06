import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, expect, test } from "vitest";
import { Switch } from "./switch.tsx";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

const host = document.createElement("div");

document.body.append(host);

const root = createRoot(host);

afterEach(() => {
  act(() => root.render(null));
});

test("a switch reports the opposite state and exposes it to assistive technology", () => {
  const seen: boolean[] = [];

  act(() => root.render(<Switch label="Labels" checked={false} onChange={(next) => seen.push(next)} />));

  const control = host.querySelector('[role="switch"]');

  expect(control?.getAttribute("aria-checked")).toBe("false");
  expect(control?.textContent).toBe("Labels");

  act(() => control?.dispatchEvent(new MouseEvent("click", { bubbles: true, detail: 1 })));

  expect(seen).toEqual([true]);
});

test("a hidden switch label stays readable to screen readers", () => {
  act(() => root.render(<Switch label="Live recalls" hideLabel checked onChange={() => undefined} />));

  expect(host.querySelector(".ui-visually-hidden")?.textContent).toBe("Live recalls");
  expect(host.querySelector('[role="switch"]')?.getAttribute("aria-checked")).toBe("true");
});
