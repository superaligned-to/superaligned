import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";

const css = readFileSync(new URL("../public/style.css", import.meta.url), "utf8");

const block = (head: string): string => {
  const at = css.indexOf(head);

  return css.slice(at, css.indexOf("\n  }", at) + 4);
};

const vars = (src: string): Map<string, string> =>
  new Map([...src.matchAll(/--([a-z-]+):\s*(#[0-9a-f]{6});/gi)].map((m) => [m[1] ?? "", m[2] ?? ""]));

const lum = (hex: string): number => {
  const n = parseInt(hex.slice(1), 16);

  const f = (c: number): number => {
    const s = c / 255;

    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };

  return 0.2126 * f(n >> 16) + 0.7152 * f((n >> 8) & 255) + 0.0722 * f(n & 255);
};

const ratio = (a: string, b: string): number => {
  const [hi, lo] = [lum(a), lum(b)].sort((x, y) => y - x);

  return ((hi ?? 0) + 0.05) / ((lo ?? 0) + 0.05);
};

const light = vars(css.slice(css.indexOf(":root {"), css.indexOf("}")));

const themes = {
  light,
  dark: new Map([...light, ...vars(block("@media (prefers-color-scheme: dark)"))]),
};

for (const [name, t] of Object.entries(themes)) {
  const get = (k: string): string => t.get(k) ?? "#000000";

  for (const bg of ["panel", "bg"]) {
    for (const fg of ["text", "muted", "healthy-fg", "degraded-fg", "down-fg"]) {
      test(`${name}: ${fg} on ${bg} reads at least 4.5:1`, () => {
        assert.ok(ratio(get(fg), get(bg)) >= 4.5);
      });
    }

    for (const dot of ["healthy", "degraded", "down"]) {
      test(`${name}: the ${dot} dot on ${bg} is at least 3:1`, () => {
        assert.ok(ratio(get(dot), get(bg)) >= 3);
      });
    }
  }

  test(`${name}: the primary button text reads on the accent fill`, () => {
    assert.ok(ratio(get("on-accent"), get("accent")) >= 4.5);
  });
}

test("the title strip appears only under the overlay titlebar", () => {
  assert.match(css, /\.titlebar\s*\{\s*display:\s*none;/);
  assert.match(css, /html\[data-titlebar="overlay"\]\s+\.titlebar\s*\{[^}]*-webkit-app-region:\s*drag;/);
});
