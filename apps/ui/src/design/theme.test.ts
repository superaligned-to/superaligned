import { afterEach, expect, test } from "vitest";
import { applyTheme, currentTheme, resolveTheme, saveTheme } from "./theme.ts";

afterEach(() => {
  localStorage.clear();
  delete document.documentElement.dataset.theme;
});

test("a saved theme wins over the system preference", () => {
  saveTheme("light");

  expect(resolveTheme()).toBe("light");
});

test("applying a theme sets the root attribute and announces it", () => {
  let n = 0;

  window.addEventListener("memory-theme", () => n++, { once: true });
  applyTheme("light");

  expect(currentTheme()).toBe("light");
  expect(n).toBe(1);
});
