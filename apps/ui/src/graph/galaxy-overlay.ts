import type { Pal as Theme } from "./galaxy-theme.ts";
import type { Target, Trail } from "./galaxy-types.ts";
import type { Basis3 } from "./graph-3d.ts";
import { nodeRadius, type Scene } from "./scene.ts";

export type OverlayContext = Pick<
  CanvasRenderingContext2D,
  | "save"
  | "restore"
  | "beginPath"
  | "rect"
  | "clip"
  | "setLineDash"
  | "arc"
  | "stroke"
  | "fill"
  | "moveTo"
  | "lineTo"
  | "fillRect"
  | "fillText"
  | "strokeText"
  | "measureText"
  | "strokeStyle"
  | "fillStyle"
  | "globalAlpha"
  | "lineWidth"
  | "lineCap"
  | "lineJoin"
  | "textAlign"
  | "textBaseline"
  | "font"
>;

const FONT = "'Geist Variable',system-ui,sans-serif";
const FONTS = Array.from({ length: 6 }, (_, i) => `600 ${i + 10}px ${FONT}`);
const COUNT_FONT = `11px ${FONT}`;
const TAU = Math.PI * 2;
const HOP_MS = 260;
const ARRIVAL_MS = 600;
const LIVE_MS = 15000;
const ANIMATION_MS = 2800;
const NO_REF = -2147483648;
const SOLID: number[] = [];
const DASHED: number[] = [5, 4];
const MAX_LABELS = 64;

interface TextRun {
  text: string;
  widths: Float32Array;
}

interface PreparedStep {
  to: number;
  from: number;
  hop: number;
  seed: boolean;
  selected: boolean;
}

interface PreparedTrail {
  trail: Trail;
  steps: PreparedStep[];
  selected: Int32Array;
  duration: number;
  hopMs: number;
}

interface LabelCache {
  clusterOrder: number[];
  maxCount: number;
  maxRadius: number;
  counts: string[];
  text: Map<number, TextRun>;
  focusText: Map<number, TextRun>;
  countWidths: Float32Array;
  boxes: Float64Array;
  refs: Int32Array;
  count: number;
  limit: number;
}

interface Cache {
  x: Float64Array;
  y: Float64Array;
  scale: Float64Array;
  stamps: Float64Array;
  frame: number;
  trails: WeakMap<readonly Trail[], PreparedTrail[]>;
  matches: WeakMap<readonly string[], Int32Array>;
  targets: WeakMap<Target, number>;
  labels?: LabelCache;
}

const caches = new WeakMap<Scene, Cache>();

const defined = <T>(value: T | null | undefined, reason: string): T => {
  if (value === undefined || value === null) throw new Error(reason);

  return value;
};

const cacheFor = (scene: Scene): Cache => {
  let cache = caches.get(scene);
  if (cache) return cache;

  const size = scene.n + scene.clusters.length;
  cache = {
    x: new Float64Array(size),
    y: new Float64Array(size),
    scale: new Float64Array(size),
    stamps: new Float64Array(size),
    frame: 0,
    trails: new WeakMap(),
    matches: new WeakMap(),
    targets: new WeakMap(),
  };
  caches.set(scene, cache);

  return cache;
};

const labelsFor = (scene: Scene, cache: Cache): LabelCache => {
  if (cache.labels) return cache.labels;

  let maxCount = 0;
  let maxRadius = 0;
  for (const cluster of scene.clusters) {
    maxCount = Math.max(maxCount, cluster.n);
    maxRadius = Math.max(maxRadius, cluster.R);
  }

  cache.labels = {
    clusterOrder: scene.clusters
      .map((_, i) => i)
      .sort((a, b) => {
        const left = defined(scene.clusters[a], "Label order references an existing cluster");
        const right = defined(scene.clusters[b], "Label order references an existing cluster");

        return right.n - left.n || right.R - left.R;
      }),
    maxCount,
    maxRadius,
    counts: scene.clusters.map((cluster) => `${cluster.n} ${cluster.n === 1 ? "memory" : "memories"}`),
    text: new Map(),
    focusText: new Map(),
    countWidths: new Float32Array(scene.clusters.length).fill(-1),
    boxes: new Float64Array(MAX_LABELS * 4),
    refs: new Int32Array(MAX_LABELS),
    count: 0,
    limit: MAX_LABELS,
  };

  return cache.labels;
};

// Nonnegative references are memories; -(cluster + 1) references an entity hub.
const resolve = (scene: Scene, id: string): number => {
  const node = scene.idx.get(id);
  if (node !== undefined) return node;

  const cluster = scene.entities.get(id);
  return cluster === undefined ? NO_REF : -(cluster + 1);
};

const targetRef = (scene: Scene, cache: Cache, target: Target | null): number => {
  if (target === null) return NO_REF;

  const cached = cache.targets.get(target);
  if (cached !== undefined) return cached;

  const ref =
    target.kind === "node"
      ? resolve(scene, target.id)
      : target.id >= 0 && target.id < scene.clusters.length
        ? -(target.id + 1)
        : NO_REF;
  cache.targets.set(target, ref);

  return ref;
};

const refsFor = (scene: Scene, ids: readonly string[]): Int32Array => {
  const refs = new Set<number>();
  for (const id of ids) {
    const ref = resolve(scene, id);
    if (ref !== NO_REF) refs.add(ref);
  }

  return Int32Array.from(refs);
};

const trailsFor = (scene: Scene, cache: Cache, trails: readonly Trail[]): PreparedTrail[] => {
  const cached = cache.trails.get(trails);
  if (cached) return cached;

  const prepared = trails.map((trail): PreparedTrail => {
    const selected = new Set(trail.sel);
    const steps: PreparedStep[] = [];
    let maxHop = 0;
    for (const step of trail.steps) {
      const to = resolve(scene, step.id);
      if (to === NO_REF) continue;

      const hop = Math.max(0, step.hop);
      steps.push({
        to,
        from: step.from === null ? NO_REF : resolve(scene, step.from),
        hop,
        seed: step.from === null,
        selected: selected.has(step.id),
      });
      maxHop = Math.max(maxHop, hop);
    }

    const hopMs = Math.min(HOP_MS, (ANIMATION_MS - ARRIVAL_MS) / Math.max(1, maxHop));
    const duration = steps.length === 0 ? 0 : maxHop * hopMs + ARRIVAL_MS;

    return { trail, steps, selected: refsFor(scene, trail.sel), duration, hopMs };
  });

  cache.trails.set(trails, prepared);

  return prepared;
};

const slotFor = (scene: Scene, ref: number): number => (ref >= 0 ? ref : scene.n - ref - 1);

const projectRef = (scene: Scene, cache: Cache, basis: Basis3, ref: number): number => {
  const slot = slotFor(scene, ref);
  if (cache.stamps[slot] === cache.frame) return slot;

  const cluster =
    ref < 0 ? defined(scene.clusters[-ref - 1], "Projected entity references an existing cluster") : undefined;
  const x = cluster ? cluster.x : defined(scene.x[ref], "Projected memory has an x coordinate");
  const y = cluster ? cluster.y : defined(scene.y[ref], "Projected memory has a y coordinate");
  const z = ref < 0 ? 0 : defined(scene.z[ref], "Projected memory has a z coordinate");
  const dx = x - basis.px;
  const dy = y - basis.py;
  const dz = z - basis.pz;
  const depth = dx * basis.fx + dy * basis.fy + dz * basis.fz;
  const scale = depth > basis.dist * 0.05 ? (basis.dist * basis.k) / depth : 0;
  cache.stamps[slot] = cache.frame;
  cache.x[slot] = basis.cx + (dx * basis.rx + dy * basis.ry + dz * basis.rz) * scale;
  cache.y[slot] = basis.cy + (dx * basis.ux + dy * basis.uy + dz * basis.uz) * scale;
  cache.scale[slot] = scale;

  return slot;
};

const visible = (cache: Cache, slot: number, width: number, height: number, margin = 24): boolean => {
  const scale = defined(cache.scale[slot], "Visibility uses a projected scale");
  const x = defined(cache.x[slot], "Visibility uses a projected x coordinate");
  const y = defined(cache.y[slot], "Visibility uses a projected y coordinate");

  return scale > 0 && x >= -margin && x <= width + margin && y >= -margin && y <= height + margin;
};

const ring = (
  ctx: OverlayContext,
  x: number,
  y: number,
  radius: number,
  color: string,
  alpha: number,
  lineWidth = 1.5,
): void => {
  ctx.strokeStyle = color;
  ctx.globalAlpha = alpha;
  ctx.lineWidth = lineWidth;
  ctx.beginPath();
  ctx.arc(x, y, radius, 0, TAU);
  ctx.stroke();
};

const textFor = (scene: Scene, cache: LabelCache, ref: number, focus: boolean): TextRun => {
  const runs = focus ? cache.focusText : cache.text;
  let run = runs.get(ref);
  if (run) return run;

  const title = (
    ref < 0
      ? defined(scene.clusters[-ref - 1], "Entity label references an existing cluster").name
      : (scene.labels[ref] ?? "")
  )
    .replace(/\s+/g, " ")
    .trim();
  const limit = focus ? 96 : 48;
  const text = title.length > limit ? `${title.slice(0, limit - 3).trimEnd()}...` : title;
  run = { text, widths: new Float32Array(6).fill(-1) };
  runs.set(ref, run);

  return run;
};

const measure = (ctx: OverlayContext, run: TextRun, size: number): number => {
  const index = size - 10;
  const width = defined(run.widths[index], "Label font size has a cached width slot");
  if (width < 0) {
    ctx.font = defined(FONTS[index], "Label font size has a prepared font");
    run.widths[index] = ctx.measureText(run.text).width;

    return defined(run.widths[index], "Measured label width occupies its cache slot");
  }

  return width;
};

const overlaps = (labels: LabelCache, x0: number, y0: number, x1: number, y1: number): boolean => {
  for (let i = 0; i < labels.count * 4; i += 4) {
    const right = defined(labels.boxes[i + 2], "Packed label has a right edge");
    const left = defined(labels.boxes[i], "Packed label has a left edge");
    const bottom = defined(labels.boxes[i + 3], "Packed label has a bottom edge");
    const top = defined(labels.boxes[i + 1], "Packed label has a top edge");
    if (x0 < right && x1 > left && y0 < bottom && y1 > top) return true;
  }

  return false;
};

const label = (
  ctx: OverlayContext,
  scene: Scene,
  cache: Cache,
  labels: LabelCache,
  theme: Theme,
  ref: number,
  slot: number,
  width: number,
  height: number,
  size: number,
  focus: boolean,
  count: boolean,
): boolean => {
  if (
    labels.count >= labels.limit ||
    width < 36 ||
    height < size + 22 + (count ? 15 : 0) ||
    !visible(cache, slot, width, height, 0)
  )
    return false;

  for (let i = 0; i < labels.count; i++) if (labels.refs[i] === ref) return false;

  const run = textFor(scene, labels, ref, focus);
  if (!run.text) return false;

  let textWidth = measure(ctx, run, size);
  const cluster = ref < 0 ? -ref - 1 : -1;
  if (count && cluster >= 0) {
    const countWidth = defined(labels.countWidths[cluster], "Cluster count has a cached width slot");
    if (countWidth < 0) {
      ctx.font = COUNT_FONT;
      labels.countWidths[cluster] = ctx.measureText(
        defined(labels.counts[cluster], "Cluster has a prepared count label"),
      ).width;
    }

    textWidth = Math.max(
      textWidth,
      defined(labels.countWidths[cluster], "Measured count width occupies its cache slot"),
    );
  }

  const boxWidth = Math.min(textWidth, focus ? 360 : 240, width - 24) + 12;
  const boxHeight = size + 10 + (count ? 15 : 0);
  const x = defined(cache.x[slot], "Label uses a projected x coordinate");
  const y = defined(cache.y[slot], "Label uses a projected y coordinate");
  const gap =
    ref < 0
      ? 13
      : Math.max(
          9,
          Math.min(
            22,
            nodeRadius(defined(scene.imp[ref], "Memory label has an importance value")) *
              defined(cache.scale[slot], "Memory label uses a projected scale") +
              5,
          ),
        );
  let x0 = 0;
  let y0 = 0;
  let placed = false;
  for (let attempt = 0; attempt < 4; attempt++) {
    x0 = attempt < 2 ? x - boxWidth / 2 : attempt === 2 ? x + gap : x - gap - boxWidth;
    y0 = attempt === 0 ? y - gap - boxHeight : attempt === 1 ? y + gap : y - boxHeight / 2;
    x0 = Math.max(6, Math.min(width - boxWidth - 6, x0));
    y0 = Math.max(6, Math.min(height - boxHeight - 6, y0));
    if (!overlaps(labels, x0 - 3, y0 - 3, x0 + boxWidth + 3, y0 + boxHeight + 3)) {
      placed = true;
      break;
    }
  }

  if (!placed) return false;

  const offset = labels.count * 4;
  labels.boxes[offset] = x0 - 3;
  labels.boxes[offset + 1] = y0 - 3;
  labels.boxes[offset + 2] = x0 + boxWidth + 3;
  labels.boxes[offset + 3] = y0 + boxHeight + 3;
  labels.refs[labels.count++] = ref;

  ctx.globalAlpha = focus ? 0.96 : 0.88;
  ctx.fillStyle = theme.bg;
  ctx.fillRect(x0, y0, boxWidth, boxHeight);
  ctx.globalAlpha = 1;
  ctx.textAlign = "center";
  ctx.textBaseline = "top";
  ctx.font = defined(FONTS[size - 10], "Label font size has a prepared font");
  ctx.lineWidth = 3;
  ctx.strokeStyle = theme.bg;
  ctx.fillStyle = theme.fg;
  ctx.strokeText(run.text, x0 + boxWidth / 2, y0 + 5, boxWidth - 12);
  ctx.fillText(run.text, x0 + boxWidth / 2, y0 + 5, boxWidth - 12);
  if (count && cluster >= 0) {
    ctx.font = COUNT_FONT;
    ctx.fillStyle = theme.mu;
    ctx.fillText(
      defined(labels.counts[cluster], "Cluster has a prepared count label"),
      x0 + boxWidth / 2,
      y0 + size + 8,
      boxWidth - 12,
    );
  }

  return true;
};

export const drawOverlay = (args: {
  ctx: OverlayContext;
  width: number;
  height: number;
  scene: Scene;
  basis: Basis3;
  theme: Theme;
  selected: Target | null;
  hover: Target | null;
  matches: readonly string[];
  trails: readonly Trail[];
  now: number;
  reducedMotion: boolean;
  labelsVisible: boolean;
}): boolean => {
  const {
    ctx,
    width,
    height,
    scene,
    basis,
    theme,
    selected,
    hover,
    matches,
    trails,
    now,
    reducedMotion,
    labelsVisible,
  } = args;
  const cache = cacheFor(scene);
  cache.frame++;
  const selectedRef = targetRef(scene, cache, selected);
  const hoverRef = targetRef(scene, cache, hover);
  let matchRefs = cache.matches.get(matches);
  if (!matchRefs) {
    matchRefs = refsFor(scene, matches);
    cache.matches.set(matches, matchRefs);
  }

  const prepared = trailsFor(scene, cache, trails);
  let busy = false;

  ctx.save();
  ctx.beginPath();
  ctx.rect(0, 0, width, height);
  ctx.clip();
  ctx.lineCap = "round";
  ctx.lineJoin = "round";
  ctx.setLineDash(SOLID);

  for (const entry of prepared) {
    const trail = entry.trail;
    const instant = reducedMotion || trail.instant;
    const age = Math.max(0, now - trail.t0);
    const live = trail.kind === "live";
    if (live && age >= LIVE_MS) continue;

    if (!instant && age < entry.duration) busy = true;

    const color = trail.color || theme.k[0];
    const alpha = live ? 0.95 : trail.kind === "try" ? 0.8 : 0.62;
    ctx.setLineDash(trail.kind === "try" ? DASHED : SOLID);
    for (const step of entry.steps) {
      const elapsed = instant ? ARRIVAL_MS : age - step.hop * entry.hopMs;
      if (elapsed < 0) continue;

      const to = projectRef(scene, cache, basis, step.to);
      if (step.from !== NO_REF) {
        const from = projectRef(scene, cache, basis, step.from);
        const fromScale = defined(cache.scale[from], "Trail origin has a projected scale");
        const toScale = defined(cache.scale[to], "Trail destination has a projected scale");
        if (fromScale > 0 && toScale > 0) {
          const progress = instant ? 1 : Math.min(1, elapsed / HOP_MS);
          const ax = defined(cache.x[from], "Trail origin has a projected x coordinate");
          const ay = defined(cache.y[from], "Trail origin has a projected y coordinate");
          const bx = ax + (defined(cache.x[to], "Trail destination has a projected x coordinate") - ax) * progress;
          const by = ay + (defined(cache.y[to], "Trail destination has a projected y coordinate") - ay) * progress;
          if (
            Math.max(ax, bx) >= 0 &&
            Math.min(ax, bx) <= width &&
            Math.max(ay, by) >= 0 &&
            Math.min(ay, by) <= height
          ) {
            ctx.globalAlpha = alpha;
            ctx.strokeStyle = color;
            ctx.lineWidth = live ? 2.2 : 1.5;
            ctx.beginPath();
            ctx.moveTo(ax, ay);
            ctx.lineTo(bx, by);
            ctx.stroke();
            if (progress < 1 && bx >= -8 && bx <= width + 8 && by >= -8 && by <= height + 8) {
              ctx.fillStyle = color;
              ctx.beginPath();
              ctx.arc(bx, by, 3, 0, TAU);
              ctx.fill();
            }
          }
        }
      }

      if (!visible(cache, to, width, height, 32)) continue;

      const x = defined(cache.x[to], "Trail point has a projected x coordinate");
      const y = defined(cache.y[to], "Trail point has a projected y coordinate");
      ctx.globalAlpha = alpha;
      ctx.fillStyle = color;
      ctx.beginPath();
      ctx.arc(x, y, step.seed ? 3.6 : step.selected ? 3 : 2, 0, TAU);
      ctx.fill();
      if (step.seed) ring(ctx, x, y, 10, color, alpha, 1.8);
      if (!instant && elapsed < ARRIVAL_MS) {
        const progress = elapsed / ARRIVAL_MS;
        ring(ctx, x, y, 7 + progress * 19, color, (1 - progress) * alpha, 1.2);
      }
    }

    ctx.setLineDash(SOLID);
    let drawn = 0;
    for (let i = 0; i < entry.selected.length && i < 4096 && drawn < 400; i++) {
      const ref = defined(entry.selected[i], "Selected trail reference is within the prepared list");
      const slot = projectRef(scene, cache, basis, ref);
      if (!visible(cache, slot, width, height)) continue;

      const x = defined(cache.x[slot], "Selected trail point has a projected x coordinate");
      const y = defined(cache.y[slot], "Selected trail point has a projected y coordinate");
      ring(ctx, x, y, 7, color, alpha, live ? 2 : 1.5);
      drawn++;
    }
  }

  let drawnMatches = 0;
  for (let i = 0; i < matchRefs.length && i < 4096 && drawnMatches < 400; i++) {
    const ref = defined(matchRefs[i], "Match reference is within the prepared list");
    const slot = projectRef(scene, cache, basis, ref);
    if (!visible(cache, slot, width, height)) continue;

    const x = defined(cache.x[slot], "Match highlight has a projected x coordinate");
    const y = defined(cache.y[slot], "Match highlight has a projected y coordinate");
    ring(ctx, x, y, ref < 0 ? 11 : 6, theme.k[2], 0.85, 1.4);
    drawnMatches++;
  }

  // Label preparation is lazy: hidden labels do not sort, format, measure or pack text.
  const labels = labelsVisible ? labelsFor(scene, cache) : null;
  if (labels) {
    labels.count = 0;
    // Screen area bounds clutter on narrow displays; zoom opens the detail budget.
    labels.limit = Math.min(
      MAX_LABELS,
      Math.max(2, Math.floor(((width * height) / 24000) * Math.min(1.8, Math.max(0.15, basis.k)))),
    );
  }

  // Draw focus first in the packing order so overview labels cannot displace it.
  for (let pass = 0; pass < 2; pass++) {
    const ref = pass === 0 ? selectedRef : hoverRef;
    if (ref === NO_REF || (pass === 1 && ref === selectedRef)) continue;

    const slot = projectRef(scene, cache, basis, ref);
    if (!visible(cache, slot, width, height, 48)) continue;

    const scale = defined(cache.scale[slot], "Focused reference has a projected scale");
    const x = defined(cache.x[slot], "Focus ring has a projected x coordinate");
    const y = defined(cache.y[slot], "Focus ring has a projected y coordinate");
    const radius =
      ref < 0
        ? Math.max(
            11,
            Math.min(
              42,
              defined(scene.clusters[-ref - 1], "Focused entity references an existing cluster").R * scale + 4,
            ),
          )
        : Math.max(
            pass === 0 ? 9 : 7,
            Math.min(24, nodeRadius(defined(scene.imp[ref], "Focused memory has an importance value")) * scale + 4),
          );
    ring(ctx, x, y, radius, pass === 0 ? theme.fg : theme.mu, 1, pass === 0 ? 2 : 1.5);
    if (labels) label(ctx, scene, cache, labels, theme, ref, slot, width, height, 12, true, ref < 0);
  }

  if (labels) {
    const detail = Math.min(1, Math.max(0, basis.k) / 0.8);
    const minCount = labels.maxCount * 0.15 * (1 - detail);
    const minRadius = Math.max(18, 34 - 12 * basis.k);
    const memoryLimit = basis.k >= 0.8 ? Math.min(24, Math.floor(labels.limit * Math.min(0.4, basis.k * 0.2))) : 0;
    const clusterLimit = Math.max(labels.count, labels.limit - memoryLimit);

    // Far views admit only substantial hubs. The count/radius summaries are cached
    // once per scene, rather than recomputing corpus importance during animation.
    for (let j = 0; j < labels.clusterOrder.length && j < 2048 && labels.count < clusterLimit; j++) {
      const clusterIndex = defined(labels.clusterOrder[j], "Cluster label candidate is within the cached order");
      const cluster = defined(scene.clusters[clusterIndex], "Cluster label candidate references an existing cluster");
      if (cluster.n < minCount && cluster.R < labels.maxRadius * 0.45 * (1 - detail)) continue;

      const ref = -(clusterIndex + 1);
      const slot = projectRef(scene, cache, basis, ref);
      if (!visible(cache, slot, width, height, 0)) continue;

      const scale = defined(cache.scale[slot], "Cluster label uses a projected scale");
      const radius = cluster.R * scale;
      if (radius < minRadius) continue;

      const size = Math.max(10, Math.min(15, Math.round(radius * 0.26)));
      label(ctx, scene, cache, labels, theme, ref, slot, width, height, size, false, radius >= 52 && scale >= 0.35);
    }

    // Importance-ordered, bounded candidates gain memory text only at close range.
    if (basis.k >= 0.8) {
      let memoryLabels = 0;
      for (
        let j = 0;
        j < scene.labelOrder.length && j < 1536 && memoryLabels < memoryLimit && labels.count < labels.limit;
        j++
      ) {
        const ref = defined(scene.labelOrder[j], "Memory label candidate is within the importance order");
        const slot = projectRef(scene, cache, basis, ref);
        if (!visible(cache, slot, width, height, 0)) continue;

        const scale = defined(cache.scale[slot], "Memory label uses a projected scale");
        const importance = defined(scene.imp[ref], "Memory label has an importance value");
        if (scale < 1 || nodeRadius(importance) * scale < 3 || importance < Math.max(0.15, 1.05 - scale * 0.25))
          continue;

        if (label(ctx, scene, cache, labels, theme, ref, slot, width, height, 11, false, false)) memoryLabels++;
      }
    }
  }

  ctx.restore();

  return busy;
};
