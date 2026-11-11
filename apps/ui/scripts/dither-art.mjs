import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const out = join(dirname(fileURLToPath(import.meta.url)), "../src/design/art");

const bayer = (n) => {
  if (n === 1) return [[0]];
  const p = bayer(n / 2);
  const m = p.length;
  const r = Array.from({ length: n }, () => Array(n).fill(0));
  for (let y = 0; y < m; y++) {
    for (let x = 0; x < m; x++) {
      const v = p[y][x] * 4;
      r[y][x] = v;
      r[y][x + m] = v + 2;
      r[y + m][x] = v + 3;
      r[y + m][x + m] = v + 1;
    }
  }
  return r;
};

const B = bayer(8);
const thr = (x, y) => (B[y % 8][x % 8] + 0.5) / 64;

const svg = (w, h, cell, on, fill) => {
  const rects = [];
  for (let y = 0; y < h; y++) {
    let x = 0;
    while (x < w) {
      if (!on(x, y)) {
        x++;
        continue;
      }
      let e = x;
      while (e < w && on(e, y)) e++;
      rects.push(`M${x * cell} ${y * cell}h${(e - x) * cell}v${cell}h${-(e - x) * cell}z`);
      x = e;
    }
  }
  return `<svg xmlns="http://www.w3.org/2000/svg" role="presentation" viewBox="0 0 ${w * cell} ${h * cell}" shape-rendering="crispEdges"><path fill="${fill}" d="${rects.join("")}"/></svg>\n`;
};

const noise = (x, y) => {
  const s = Math.sin(x * 12.9898 + y * 78.233) * 43758.5453;
  return s - Math.floor(s);
};

const orb = (x, y, n) => {
  const c = (n - 1) / 2;
  const dx = (x - c) / c;
  const dy = (y - c) / c;
  const d = Math.hypot(dx, dy);
  if (d > 1) return 0;
  const lit = 1 - Math.hypot(dx + 0.35, dy + 0.4) / 1.6;
  const rim = d > 0.82 ? 0.15 : 0;
  return Math.max(0, Math.min(1, lit + rim));
};

const field = (x, y, w, h) => {
  const u = x / w;
  const v = y / h;
  const wave = Math.sin(u * 7 + Math.sin(v * 5) * 1.4) * 0.5 + Math.sin(u * 3 - v * 4) * 0.5;
  const fall = (1 - u) ** 1.6 * 0.75 + 0.1;
  return Math.max(0, Math.min(1, fall * (0.55 + 0.45 * (wave * 0.5 + 0.5)) + (noise(x, y) - 0.5) * 0.04));
};

mkdirSync(out, { recursive: true });

const N = 32;
writeFileSync(
  join(out, "mark.svg"),
  svg(N, N, 1, (x, y) => orb(x, y, N) > thr(x, y), "#000"),
);
writeFileSync(
  join(out, "favicon.svg"),
  svg(N, N, 1, (x, y) => orb(x, y, N) > thr(x, y), "#ff5c93"),
);
writeFileSync(
  join(out, "field.svg"),
  svg(160, 90, 1, (x, y) => field(x, y, 160, 90) > thr(x, y), "#000"),
);
writeFileSync(
  join(out, "grain.svg"),
  svg(64, 64, 1, (x, y) => 0.18 > thr(x, y) && noise(x, y) > 0.35, "#000"),
);
