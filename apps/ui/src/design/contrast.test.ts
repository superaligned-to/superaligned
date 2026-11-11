import { readFileSync } from "node:fs";
import { describe, expect, it } from "vitest";

const css = readFileSync("src/design/tokens.css", "utf8");

const block = (head: string): string => {
  const at = css.indexOf(head);
  const end = css.indexOf("}", at);

  return css.slice(at, end);
};

const vars = (src: string): Map<string, string> =>
  new Map([...src.matchAll(/--ui-([a-z0-9-]+):\s*([^;]+);/g)].map((m) => [m[1] ?? "", (m[2] ?? "").trim()]));

type Rgb = [number, number, number];

const rgb = (v: string): Rgb => {
  const hex = /^#([0-9a-f]{6})$/i.exec(v);

  if (hex) {
    const n = parseInt(hex[1] ?? "0", 16);

    return [(n >> 16) & 255, (n >> 8) & 255, n & 255];
  }

  const m = /rgba\((\d+),\s*(\d+),\s*(\d+)/.exec(v);

  return [Number(m?.[1]), Number(m?.[2]), Number(m?.[3])];
};

const alpha = (v: string): number => Number(/rgba\([^)]*,\s*([\d.]+)\)/.exec(v)?.[1] ?? 1);

const over = (fg: string, bg: Rgb): Rgb => {
  const a = alpha(fg);

  const [r, g, b] = rgb(fg);

  return [r * a + bg[0] * (1 - a), g * a + bg[1] * (1 - a), b * a + bg[2] * (1 - a)];
};

const lum = ([r, g, b]: Rgb): number => {
  const f = (c: number): number => {
    const s = c / 255;

    return s <= 0.03928 ? s / 12.92 : ((s + 0.055) / 1.055) ** 2.4;
  };

  return 0.2126 * f(r) + 0.7152 * f(g) + 0.0722 * f(b);
};

const ratio = (a: Rgb, b: Rgb): number => {
  const [hi, lo] = lum(a) > lum(b) ? [lum(a), lum(b)] : [lum(b), lum(a)];

  return (hi + 0.05) / (lo + 0.05);
};

const themes = {
  dark: vars(block(":root {")),
  light: new Map([...vars(block(":root {")), ...vars(block(':root[data-theme="light"]'))]),
};

describe.each(Object.entries(themes))("%s tokens", (_name, t) => {
  const get = (k: string): string => t.get(k) ?? "";

  it.each([
    ["fg", "canvas", 7],
    ["fg-2", "surface", 7],
    ["fg-3", "surface", 4.5],
    ["fg-3", "sunken", 4.5],
    ["fg-4", "canvas", 4.5],
    ["accent-fg", "surface", 4.5],
    ["ok-fg", "surface", 4.5],
    ["warn-fg", "surface", 4.5],
    ["danger-fg", "surface", 4.5],
  ])("%s on %s reads at least %f:1", (fg, bg, min) => {
    expect(ratio(rgb(get(fg)), rgb(get(bg)))).toBeGreaterThanOrEqual(min);
  });

  it.each(["accent", "ok", "warn", "danger"])("%s-fg reads on its tonal fill", (k) => {
    const base = rgb(get("surface"));

    expect(ratio(rgb(get(`${k}-fg`)), over(get(`${k}-soft`), base))).toBeGreaterThanOrEqual(4.5);
  });

  it("keeps the active nav text readable on the accent fill", () => {
    expect(ratio(rgb(get("fg")), over(get("accent-soft"), rgb(get("sunken"))))).toBeGreaterThanOrEqual(7);
  });
});
