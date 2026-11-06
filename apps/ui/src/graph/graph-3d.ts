export interface Basis3 {
  px: number;
  py: number;
  pz: number;
  rx: number;
  ry: number;
  rz: number;
  ux: number;
  uy: number;
  uz: number;
  fx: number;
  fy: number;
  fz: number;
  dist: number;
  near: number;
  span: number;
  k: number;
  cx: number;
  cy: number;
}

export interface Proj {
  x: number;
  y: number;
  /** Distance along the view axis. The painter's key. */
  d: number;
  /** Screen pixels per world unit here, so a radius or a width can be scaled. */
  s: number;
  /** 0 at the near edge of the corpus, 1 at the far edge. */
  u: number;
}

export const project = (b: Basis3, x: number, y: number, z: number): Proj => {
  const dx = x - b.px;
  const dy = y - b.py;
  const dz = z - b.pz;
  const d = dx * b.fx + dy * b.fy + dz * b.fz;
  const s = (b.dist * b.k) / Math.max(d, b.dist * 0.05);
  return {
    x: b.cx + (dx * b.rx + dy * b.ry + dz * b.rz) * s,
    y: b.cy + (dx * b.ux + dy * b.uy + dz * b.uz) * s,
    d,
    s,
    u: Math.min(1, Math.max(0, (d - b.near) / b.span)),
  };
};
