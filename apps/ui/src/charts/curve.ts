export type Point = { x: number; y: number };

const fmt = (n: number): string => (Math.round(n * 100) / 100).toString();

function slopes(pts: readonly Point[]): number[] {
  const out: number[] = [];

  for (let i = 0; i + 1 < pts.length; i += 1) {
    const a = pts[i];

    const b = pts[i + 1];

    if (a && b) {
      const dx = b.x - a.x;

      out.push(dx === 0 ? 0 : (b.y - a.y) / dx);
    }
  }

  return out;
}

function tangents(m: readonly number[]): number[] {
  const t = m.map((_, i) => {
    const prev = m[i - 1];

    const cur = m[i] ?? 0;

    if (prev === undefined) {
      return cur;
    }

    return prev * cur <= 0 ? 0 : (prev + cur) / 2;
  });

  t.push(m.at(-1) ?? 0);

  for (let i = 0; i < m.length; i += 1) {
    const mi = m[i] ?? 0;

    if (mi === 0) {
      t[i] = 0;
      t[i + 1] = 0;
      continue;
    }

    const a = (t[i] ?? 0) / mi;

    const b = (t[i + 1] ?? 0) / mi;

    const s = a * a + b * b;

    if (s > 9) {
      const k = 3 / Math.sqrt(s);

      t[i] = k * a * mi;
      t[i + 1] = k * b * mi;
    }
  }

  return t;
}

// Fritsch-Carlson monotone cubic: no overshoot, so a count curve never dips below zero or invents a peak.
export function curvePath(pts: readonly Point[]): string {
  const first = pts[0];

  if (!first) {
    return "";
  }

  const t = tangents(slopes(pts));

  let d = `M${fmt(first.x)},${fmt(first.y)}`;

  for (let i = 0; i + 1 < pts.length; i += 1) {
    const a = pts[i];

    const b = pts[i + 1];

    if (!a || !b) {
      continue;
    }

    const h = (b.x - a.x) / 3;

    const ta = t[i] ?? 0;

    const tb = t[i + 1] ?? 0;

    d += ` C${fmt(a.x + h)},${fmt(a.y + ta * h)} ${fmt(b.x - h)},${fmt(b.y - tb * h)} ${fmt(b.x)},${fmt(b.y)}`;
  }

  return d;
}

export function areaPath(pts: readonly Point[], baseY: number): string {
  const first = pts[0];

  const last = pts.at(-1);

  if (!first || !last) {
    return "";
  }

  return `${curvePath(pts)} L${fmt(last.x)},${fmt(baseY)} L${fmt(first.x)},${fmt(baseY)} Z`;
}

export function niceMax(max: number): number {
  if (!(max > 0)) {
    return 1;
  }

  const p = 10 ** Math.floor(Math.log10(max));

  for (const k of [1, 2, 5, 10]) {
    if (k * p >= max) {
      return k * p;
    }
  }

  return 10 * p;
}

const polar = (cx: number, cy: number, r: number, angle: number): Point => ({
  x: cx + r * Math.cos(angle),
  y: cy + r * Math.sin(angle),
});

// A full ring is drawn as two halves so the SVG arc flags stay valid.
export function arcPath(cx: number, cy: number, r0: number, r1: number, a0: number, a1: number): string {
  const span = a1 - a0;

  if (span >= Math.PI * 2 - 1e-6) {
    const mid = a0 + Math.PI;

    return `${arcPath(cx, cy, r0, r1, a0, mid)} ${arcPath(cx, cy, r0, r1, mid, a1)}`;
  }

  const large = span > Math.PI ? 1 : 0;

  const o0 = polar(cx, cy, r1, a0);

  const o1 = polar(cx, cy, r1, a1);

  const i0 = polar(cx, cy, r0, a1);

  const i1 = polar(cx, cy, r0, a0);

  return (
    `M${fmt(o0.x)},${fmt(o0.y)} A${fmt(r1)},${fmt(r1)} 0 ${large} 1 ${fmt(o1.x)},${fmt(o1.y)}` +
    ` L${fmt(i0.x)},${fmt(i0.y)} A${fmt(r0)},${fmt(r0)} 0 ${large} 0 ${fmt(i1.x)},${fmt(i1.y)} Z`
  );
}
