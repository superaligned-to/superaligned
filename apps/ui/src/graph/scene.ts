import { CATS, type Cluster, layoutClusters } from "./cluster-layout.ts";
import { type Pal, rgb01 } from "./galaxy-theme.ts";
import type { Target } from "./galaxy-types.ts";
import { GPU_LINE_FLOATS, GPU_NODE_FLOATS, type GpuGeometry } from "./gpu.ts";
import { type Basis3, project } from "./graph-3d.ts";
import type { GraphPayload } from "./payload.ts";

export interface Scene {
  rev: number;
  n: number;
  ids: string[];
  idx: Map<string, number>;
  x: Float32Array;
  y: Float32Array;
  z: Float32Array;
  cat: Uint8Array;
  imp: Float32Array;
  clu: Int32Array;
  ea: Int32Array;
  eb: Int32Array;
  ek: Uint8Array;
  labels: string[];
  labelOrder: Uint32Array;
  entities: Map<string, number>;
  clusters: Cluster[];
  ext: number;
  bx: [number, number, number, number];
}

let revs = 0;

export const nodeRadius = (importance: number): number => 2.2 + Math.max(0, Math.min(1, importance)) * 1.6;

export const buildScene = (payload: GraphPayload): Scene => {
  const layout = layoutClusters(payload);
  const nodes = payload.nodes.filter((node) => node.kind === "memory" && layout.pos.has(node.id));
  const n = nodes.length;
  const ids = new Array<string>(n);
  const idx = new Map<string, number>();
  const labels = new Array<string>(n);
  const entities = new Map<string, number>();
  for (const node of payload.nodes) {
    if (node.kind !== "entity") {
      continue;
    }

    const pos = layout.pos.get(node.id);
    if (pos) {
      entities.set(node.id, pos.cluster);
    }
  }

  const x = new Float32Array(n);
  const y = new Float32Array(n);
  const z = new Float32Array(n);
  const cat = new Uint8Array(n);
  const imp = new Float32Array(n);
  const clu = new Int32Array(n);
  let ext = 0;
  for (let i = 0; i < n; i++) {
    const node = nodes[i];
    const pos = node === undefined ? undefined : layout.pos.get(node.id);
    if (node === undefined || pos === undefined) {
      continue;
    }

    ids[i] = node.id;
    idx.set(node.id, i);
    x[i] = pos.x;
    y[i] = pos.y;
    z[i] = pos.z;
    labels[i] = (node.content?.replace(/\s+/g, " ").trim() || node.id).slice(0, 160);
    const category = CATS.indexOf(node.category ?? "");
    cat[i] = category < 0 ? CATS.length - 1 : category;
    imp[i] = node.importance;
    clu[i] = pos.cluster;
    ext = Math.max(ext, Math.hypot(pos.x, pos.y, pos.z));
  }

  const ea: number[] = [];
  const eb: number[] = [];
  const ek: number[] = [];
  for (const edge of payload.edges) {
    const kind = edge.kind === "derived_from" ? 0 : edge.kind === "supersedes" ? 1 : edge.kind === "co_occurs" ? 3 : -1;
    const a = idx.get(edge.from);
    const b = idx.get(edge.to);
    if (kind < 0 || a === undefined || b === undefined) {
      continue;
    }

    ea.push(a);
    eb.push(b);
    ek.push(kind);
  }

  let x0 = Infinity;
  let x1 = -Infinity;
  let y0 = Infinity;
  let y1 = -Infinity;
  for (const c of layout.clusters) {
    x0 = Math.min(x0, c.x - c.R);
    x1 = Math.max(x1, c.x + c.R);
    y0 = Math.min(y0, c.y - c.R);
    y1 = Math.max(y1, c.y + c.R);
  }
  if (!Number.isFinite(x0)) {
    x0 = -100;
    x1 = 100;
    y0 = -100;
    y1 = 100;
  }

  const labelOrder = Uint32Array.from(
    Array.from({ length: n }, (_, i) => i).sort((a, b) => (imp[b] ?? 0) - (imp[a] ?? 0) || a - b),
  );
  return {
    rev: ++revs,
    n,
    ids,
    idx,
    labels,
    labelOrder,
    entities,
    x,
    y,
    z,
    cat,
    imp,
    clu,
    ea: Int32Array.from(ea),
    eb: Int32Array.from(eb),
    ek: Uint8Array.from(ek),
    clusters: layout.clusters,
    ext: Math.max(ext, 60),
    bx: [x0, x1, y0, y1],
  };
};

export const edgeCut = (k: number): number => 380 / 2 ** Math.round(Math.log2(Math.max(0.01, k)));

export const geometry = (sc: Scene, pal: Pal, k: number): GpuGeometry => {
  const nodes = new Float32Array(sc.n * GPU_NODE_FLOATS);
  const cols = pal.c.map(rgb01);
  for (let i = 0; i < sc.n; i++) {
    const o = i * GPU_NODE_FLOATS;
    const category = sc.cat[i];
    const fallback = cols[cols.length - 1];
    const color = category === undefined ? fallback : (cols[category] ?? fallback);
    const x = sc.x[i];
    const y = sc.y[i];
    const z = sc.z[i];
    const importance = sc.imp[i];
    if (color === undefined || x === undefined || y === undefined || z === undefined || importance === undefined) {
      continue;
    }

    nodes[o] = x;
    nodes[o + 1] = y;
    nodes[o + 2] = z;
    nodes[o + 3] = nodeRadius(importance);
    nodes[o + 8] = color[0];
    nodes[o + 9] = color[1];
    nodes[o + 10] = color[2];
    nodes[o + 11] = 0.55 + 0.4 * importance;
  }

  const lines: number[] = [];
  const colors = pal.k.map(rgb01);
  const cut = edgeCut(k);
  for (let e = 0; e < sc.ea.length; e++) {
    const a = sc.ea[e];
    const b = sc.eb[e];
    const kind = sc.ek[e];
    if (a === undefined || b === undefined || kind === undefined) {
      continue;
    }

    const color = colors[kind];
    const ax = sc.x[a];
    const ay = sc.y[a];
    const az = sc.z[a];
    const bx = sc.x[b];
    const by = sc.y[b];
    const bz = sc.z[b];
    if (
      color === undefined ||
      ax === undefined ||
      ay === undefined ||
      az === undefined ||
      bx === undefined ||
      by === undefined ||
      bz === undefined
    ) {
      continue;
    }
    if (Math.hypot(ax - bx, ay - by, az - bz) > (kind === 3 ? cut * 0.5 : cut)) {
      continue;
    }

    lines.push(
      ax,
      ay,
      az,
      1.1,
      bx,
      by,
      bz,
      kind === 1 ? 6 : 0,
      color[0],
      color[1],
      color[2],
      kind === 3 ? 0.08 : 0.5,
      0,
      0,
      0,
      0,
    );
  }

  return {
    key: `${sc.rev}:${Math.round(Math.log2(Math.max(0.01, k)))}:${pal.dark}`,
    nodes,
    nodeCount: sc.n,
    lines: new Float32Array(lines),
    lineCount: lines.length / GPU_LINE_FLOATS,
  };
};

export const pick = (sc: Scene, basis: Basis3, px: number, py: number): Target | null => {
  let best = -1;
  let distance = Infinity;
  for (let i = 0; i < sc.n; i++) {
    const x = sc.x[i];
    const y = sc.y[i];
    const z = sc.z[i];
    const importance = sc.imp[i];
    if (x === undefined || y === undefined || z === undefined || importance === undefined) {
      continue;
    }

    const p = project(basis, x, y, z);
    const dx = p.x - px;
    const dy = p.y - py;
    const d = dx * dx + dy * dy;
    if (p.d <= basis.dist * 0.05) {
      continue;
    }

    const r = Math.max(5, nodeRadius(importance) * p.s + 3);
    if (d <= r * r && d < distance) {
      distance = d;
      best = i;
    }
  }
  if (best >= 0) {
    const id = sc.ids[best];
    if (id !== undefined) {
      return { kind: "node", id };
    }
  }

  let selected = -1;
  let radius = Infinity;
  for (const c of sc.clusters) {
    const p = project(basis, c.x, c.y, 0);
    const r = c.R * p.s;
    if (p.d > basis.dist * 0.05 && Math.hypot(p.x - px, p.y - py) <= r && r < radius) {
      radius = r;
      selected = c.id;
    }
  }

  return selected >= 0 ? { kind: "cluster", id: selected } : null;
};
