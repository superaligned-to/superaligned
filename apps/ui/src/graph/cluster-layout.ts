import { bareEntityName } from "./inspect.ts";
import type { EntitySubtype, GraphPayload, RawNode } from "./payload.ts";

type ClusterSub = EntitySubtype | "other";

interface Sector {
  cat: string;
  a0: number;
  sp: number;
  n: number;
}

export interface Cluster {
  id: number;
  name: string;
  sub: ClusterSub;
  parent: number;
  x: number;
  y: number;
  R: number;
  r0: number;
  n: number;
  h: number;
  sectors: Sector[];
}

interface Placed {
  x: number;
  y: number;
  z: number;
  cluster: number;
}

interface ClusterLayout {
  clusters: Cluster[];
  pos: Map<string, Placed>;
}

export const CATS: readonly string[] = [
  "fact",
  "decision",
  "procedure",
  "principle",
  "commitment",
  "preference",
  "moment",
  "relationship",
  "skill",
];

const GOLDEN = Math.PI * (3 - Math.sqrt(5));

const PHI = 0.6180339887;

const UNASSIGNED = "unassigned";

const ENT_PREFIX = "entity:";

const defined = <T>(value: T | undefined, reason: string): T => {
  if (value === undefined) {
    throw new Error(reason);
  }

  return value;
};

interface Ent {
  name: string;
  sub: ClusterSub;
  n: number;
  parent: Ent | null;
  kids: Ent[];
  mem: RawNode[];
  idx: number;
  r0: number;
  R: number;
  x: number;
  y: number;
  rx: number;
  ry: number;
}

const entName = (id: string): string => (id.startsWith(ENT_PREFIX) ? id.slice(ENT_PREFIX.length) : id).toLowerCase();

const byId = (a: RawNode, b: RawNode): number => (a.id < b.id ? -1 : a.id > b.id ? 1 : 0);

const byAge = (a: RawNode, b: RawNode): number => {
  const x = a.created ?? "";
  const y = b.created ?? "";
  return x < y ? -1 : x > y ? 1 : byId(a, b);
};

const byImp = (a: RawNode, b: RawNode): number => b.importance - a.importance || byId(a, b);

export const catIndex = (name: string | undefined): number => {
  if (!name) {
    return CATS.length - 1;
  }

  const known = CATS.indexOf(name);

  if (known >= 0) {
    return known;
  }

  let h = 0;

  for (let i = 0; i < name.length; i++) {
    h = (h * 31 + name.charCodeAt(i)) >>> 0;
  }

  return h % CATS.length;
};

const catRank = (c: string): number => {
  const i = CATS.indexOf(c);
  return i < 0 ? CATS.length : i;
};

const bySector = (a: string, b: string): number => catRank(a) - catRank(b) || (a < b ? -1 : a > b ? 1 : 0);

const pack = (kids: Ent[], r0: number): [number, number][] | null => {
  const placed: [number, number, number][] = [];
  const out: [number, number][] = [];
  for (const c of kids) {
    let found = false;
    for (let k = 0; Math.sqrt(k) * 5 <= r0; k++) {
      const rad = Math.sqrt(k) * 5;
      const a = k * GOLDEN;
      const x = Math.cos(a) * rad;
      const y = Math.sin(a) * rad;
      if (rad + c.R > r0 - 2) continue;
      let ok = true;
      for (const [px, py, pr] of placed) {
        const d = c.R + pr + 3;
        if ((x - px) ** 2 + (y - py) ** 2 < d * d) {
          ok = false;
          break;
        }
      }
      if (!ok) continue;
      placed.push([x, y, c.R]);
      out.push([x, y]);
      found = true;
      break;
    }
    if (!found) return null;
  }
  return out;
};

const size = (e: Ent): void => {
  for (const c of e.kids) size(c);
  const own = 26 + Math.sqrt(e.n) * 7.2;
  if (!e.kids.length) {
    e.r0 = 0;
    e.R = own;
    return;
  }
  e.kids.sort((a, b) => b.R - a.R || a.idx - b.idx);
  let mx = 0;
  let sq = 0;
  for (const c of e.kids) {
    mx = Math.max(mx, c.R);
    sq += c.R * c.R;
  }
  let r0 = Math.max(mx * 1.1, Math.sqrt(sq) * 1.15) + 4;
  let rel = pack(e.kids, r0);
  while (!rel) {
    r0 *= 1.05;
    rel = pack(e.kids, r0);
  }
  for (let i = 0; i < e.kids.length; i++) {
    const child = defined(e.kids[i], "Packed child index must exist");
    const position = defined(rel[i], "Every packed child must have a position");
    child.rx = position[0];
    child.ry = position[1];
  }
  e.r0 = r0;
  e.R = Math.sqrt(r0 * r0 + own * own * 0.5);
};

const placeKids = (e: Ent): void => {
  for (const c of e.kids) {
    c.x = e.x + c.rx;
    c.y = e.y + c.ry;
    placeKids(c);
  }
};

const placeTops = (tops: Ent[]): void => {
  const cell = 256;
  const grid = new Map<number, [number, number, number][]>();
  const key = (gx: number, gy: number): number => (gx + 4096) * 8192 + (gy + 4096);
  let big = 0;
  for (const t of tops) big = Math.max(big, t.R);
  for (const e of tops) {
    const reach = e.R + big + 14;
    let k = 0;
    let x = 0;
    let y = 0;
    for (; ; k++) {
      const rad = Math.sqrt(k) * 38;
      const a = k * GOLDEN;
      x = Math.cos(a) * rad;
      y = Math.sin(a) * rad;
      let ok = true;
      const gx0 = Math.floor((x - reach) / cell);
      const gx1 = Math.floor((x + reach) / cell);
      const gy0 = Math.floor((y - reach) / cell);
      const gy1 = Math.floor((y + reach) / cell);
      scan: for (let gx = gx0; gx <= gx1; gx++) {
        for (let gy = gy0; gy <= gy1; gy++) {
          const cellItems = grid.get(key(gx, gy));
          if (!cellItems) continue;
          for (const [px, py, pr] of cellItems) {
            const d = e.R + pr + 14;
            if ((x - px) ** 2 + (y - py) ** 2 < d * d) {
              ok = false;
              break scan;
            }
          }
        }
      }
      if (ok) break;
    }
    e.x = Math.round(x);
    e.y = Math.round(y);
    const kk = key(Math.floor(x / cell), Math.floor(y / cell));
    const list = grid.get(kk);
    if (list) list.push([x, y, e.R]);
    else grid.set(kk, [[x, y, e.R]]);
  }
};

const homes = (p: GraphPayload): Map<string, string> => {
  const kind = new Map<string, RawNode>();
  for (const n of p.nodes) kind.set(n.id, n);
  const home = new Map<string, string>();
  for (const e of p.edges) {
    if (e.kind !== "about") continue;
    const a = kind.get(e.from);
    const b = kind.get(e.to);
    if (!a || !b) continue;
    const mem = a.kind === "memory" ? a : b.kind === "memory" ? b : null;
    const ent = a.kind === "entity" ? a : b.kind === "entity" ? b : null;
    if (!mem || !ent || home.has(mem.id)) continue;
    home.set(mem.id, ent.id);
  }
  return home;
};

export const layoutClusters = (p: GraphPayload): ClusterLayout => {
  const sub = new Map<string, ClusterSub>();
  for (const n of p.nodes) if (n.kind === "entity") sub.set(n.id, n.subtype ?? "other");
  const home = homes(p);
  const mems = p.nodes.filter((n) => n.kind === "memory").sort(byAge);
  const ents = new Map<string, Ent>();
  const mk = (name: string, s: ClusterSub): Ent => {
    const e: Ent = {
      name,
      sub: s,
      n: 0,
      parent: null,
      kids: [],
      mem: [],
      idx: 0,
      r0: 0,
      R: 0,
      x: 0,
      y: 0,
      rx: 0,
      ry: 0,
    };
    ents.set(name, e);
    return e;
  };
  for (const m of mems) {
    const id = home.get(m.id);
    const name = id ? entName(id) : UNASSIGNED;
    const s: ClusterSub = id ? (sub.get(id) ?? "other") : "other";
    const e = ents.get(name) ?? mk(name, s);
    if (e.sub === "other" && s !== "other") e.sub = s;
    e.mem.push(m);
    e.n++;
  }
  const list = [...ents.values()].sort((a, b) => b.n - a.n || (a.name < b.name ? -1 : 1));
  list.forEach((e, i) => {
    e.idx = i;
  });
  for (const e of list) {
    let best: Ent | null = null;
    for (let i = e.name.lastIndexOf("-"); i > 0; i = e.name.lastIndexOf("-", i - 1)) {
      const par = ents.get(e.name.slice(0, i));
      if (par && par !== e) {
        best = par;
        break;
      }
    }
    e.parent = best;
    if (best) best.kids.push(e);
  }
  for (const e of list) if (!e.parent) size(e);
  const tops = list.filter((e) => !e.parent);
  placeTops(tops);
  for (const e of tops) placeKids(e);

  const gidx = new Map<string, number>();
  mems.forEach((m, i) => {
    gidx.set(m.id, i);
  });
  const pos = new Map<string, Placed>();
  const clusters: Cluster[] = list.map((e) => {
    const cats = new Map<string, number>();
    for (const m of e.mem) {
      const c = m.category ?? "";
      cats.set(c, (cats.get(c) ?? 0) + 1);
    }
    const order = [...cats.keys()].sort(bySector);
    const tot = e.mem.length;
    const spans = new Map<string, [number, number]>();
    const sectors: Sector[] = [];
    let a0 = -Math.PI / 2;
    for (const c of order) {
      const cn = cats.get(c) ?? 0;
      const sp = (2 * Math.PI * cn) / tot;
      spans.set(c, [a0, sp]);
      sectors.push({ cat: c, a0, sp, n: cn });
      a0 += sp;
    }
    const rin = e.kids.length ? e.r0 + 8 : 14;
    const h = 20 + Math.sqrt(e.n) * 13;
    const seen = new Map<string, number>();
    for (const m of e.mem.slice().sort(byImp)) {
      const c = m.category ?? "";
      const r = seen.get(c) ?? 0;
      seen.set(c, r + 1);
      const sp = defined(spans.get(c), "Every memory category must have a sector");
      const cn = defined(cats.get(c), "Every memory category must have a count");
      const frac = (r * PHI) % 1;
      const rad = rin + Math.sqrt((r + 1) / (cn + 1)) * (e.R - 4 - rin);
      const ang = sp[0] + sp[1] * (0.06 + 0.88 * frac);
      const x = Math.round((e.x + Math.cos(ang) * rad) * 10) / 10;
      const y = Math.round((e.y + Math.sin(ang) * rad) * 10) / 10;
      const i = defined(gidx.get(m.id), "Every memory must have a layout index");
      const d = Math.min(1, Math.hypot(x - e.x, y - e.y) / e.R);
      const side = (Math.imul(i, 2654435761) >>> 13) & 1 ? 1 : -1;
      const z = side * h * Math.sqrt(Math.max(0, 1 - d * d)) * (0.45 + 0.55 * ((i * PHI) % 1));
      pos.set(m.id, { x, y, z, cluster: e.idx });
    }
    return {
      id: e.idx,
      name: bareEntityName(e.name),
      sub: e.sub,
      parent: e.parent ? e.parent.idx : -1,
      x: e.x,
      y: e.y,
      R: e.R,
      r0: e.r0,
      n: e.n,
      h,
      sectors,
    };
  });
  for (const id of sub.keys()) {
    const e = ents.get(entName(id));
    if (e) pos.set(id, { x: e.x, y: e.y, z: 0, cluster: e.idx });
  }
  return { clusters, pos };
};
