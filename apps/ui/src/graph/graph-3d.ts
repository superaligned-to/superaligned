import type { SimNode } from "./types";

export type Dim = "2d" | "3d";

export interface Cam3 {
  az: number;
  el: number;
  vaz: number;
  vel: number;
}

/**
 * Past this the camera would pass through a pole, the up vector would flip and
 * the whole field would appear to turn inside out mid-drag.
 */
export const EL_MAX = 1.42;

/** Where the camera rests, in graph radii. Decides how hard perspective bites. */
const ORBIT = 2.6;

const ORBIT_RATE = 0.0062;
const GLIDE = 0.9;

export const ENTER = { az: 0.62, el: -0.4 };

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

/** How far the Cells volume reaches from its origin. */
export const extent3 = (list: SimNode[], zMix: number): number => {
  let r = 0;
  for (const n of list) r = Math.max(r, Math.hypot(n.x, n.y, n.z * zMix));
  return r;
};

/**
 * The camera is placed by angle rather than by matrix: with elevation clamped
 * the basis has a closed form and needs no normalising.
 *
 * Screen y still grows downward, so `u` is the screen-down axis and a plain
 * z = 0 field at az = el = 0 projects to exactly the flat view's transform.
 */
export const basis3 = (
  cam: Cam3,
  radius: number,
  k: number,
  cx: number,
  cy: number,
): Basis3 => {
  const r = Math.max(60, radius);
  const dist = r * ORBIT;
  const ce = Math.cos(cam.el);
  const se = Math.sin(cam.el);
  const ca = Math.cos(cam.az);
  const sa = Math.sin(cam.az);
  return {
    px: sa * ce * dist,
    py: se * dist,
    pz: ca * ce * dist,
    rx: ca,
    ry: 0,
    rz: -sa,
    ux: -sa * se,
    uy: ce,
    uz: -ca * se,
    fx: -sa * ce,
    fy: -se,
    fz: -ca * ce,
    dist,
    near: dist - r,
    span: 2 * r,
    k,
    cx,
    cy,
  };
};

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

/** A screen drag turned into a move across the plane the camera faces. */
export const unproject = (
  b: Basis3,
  dx: number,
  dy: number,
  s: number,
): { x: number; y: number; z: number } => ({
  x: (dx * b.rx + dy * b.ux) / s,
  y: (dx * b.ry + dy * b.uy) / s,
  z: (dx * b.rz + dy * b.uz) / s,
});

export const orbit = (cam: Cam3, dx: number, dy: number): void => {
  cam.vaz = dx * ORBIT_RATE;
  cam.vel = -dy * ORBIT_RATE;
  cam.az += cam.vaz;
  cam.el = Math.min(EL_MAX, Math.max(-EL_MAX, cam.el + cam.vel));
};

/** Carries a released drag on for a moment so the field settles rather than stops. */
export const glide = (cam: Cam3): void => {
  if (Math.abs(cam.vaz) < 1e-4 && Math.abs(cam.vel) < 1e-4) {
    cam.vaz = 0;
    cam.vel = 0;
    return;
  }
  cam.az += cam.vaz;
  cam.el = Math.min(EL_MAX, Math.max(-EL_MAX, cam.el + cam.vel));
  cam.vaz *= GLIDE;
  cam.vel *= GLIDE;
};
