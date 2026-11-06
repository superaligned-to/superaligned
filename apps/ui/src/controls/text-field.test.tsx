import { act } from "react";
import { createRoot } from "react-dom/client";
import { afterEach, expect, test } from "vitest";
import { TextField } from "./text-field.tsx";

Object.assign(globalThis, { IS_REACT_ACT_ENVIRONMENT: true });

const host = document.createElement("div");

document.body.append(host);

const root = createRoot(host);

afterEach(() => {
  act(() => root.render(null));
});

const type = (input: HTMLInputElement, text: string): void => {
  const setter = Object.getOwnPropertyDescriptor(HTMLInputElement.prototype, "value")?.set;

  setter?.call(input, text);
  input.dispatchEvent(new Event("input", { bubbles: true }));
};

test("a text field labels its input and reports typed text as a string", () => {
  const seen: string[] = [];

  act(() =>
    root.render(<TextField label="Search memories" type="search" value="" onChange={(next) => seen.push(next)} />),
  );

  const input = host.querySelector("input");

  const label = host.querySelector("label");

  expect(input?.type).toBe("search");
  expect(label?.htmlFor).toBe(input?.id);

  if (input) {
    act(() => type(input, "rust"));
  }

  expect(seen).toEqual(["rust"]);
});

test("a text field forwards accessibility attributes to the input", () => {
  act(() =>
    root.render(<TextField label="Search" hideLabel value="x" aria-describedby="summary" onChange={() => undefined} />),
  );

  expect(host.querySelector("input")?.getAttribute("aria-describedby")).toBe("summary");
  expect(host.querySelector("label")?.className).toBe("ui-visually-hidden");
});
