import type { Basis3 } from "./graph-3d.ts";

export const PD = 4200;

export const K_MIN = 0.01;

export const K_MAX = 8;

export interface Cam {
  x: number;
  y: number;
  z: number;
  k: number;
  yaw: number;
  pitch: number;
}

interface Fly {
  x0: number;
  y0: number;
  z0: number;
  k0: number;
  x1: number;
  y1: number;
  z1: number;
  k1: number;
  t0: number;
  ms: number;
}

export interface CamState {
  cam: Cam;
  drag: boolean;
  fly: Fly | null;
  sv: number;
  last: number;
}

export interface Frame {
  w: number;
  h: number;
  bx: readonly [number, number, number, number];
}

export const makeCam = (): CamState => ({
  cam: { x: 0, y: 0, z: 0, k: 1, yaw: 0.45, pitch: 0.62 },
  drag: false,
  fly: null,
  sv: 0,
  last: 0,
});

const spinRate = (k: number): number => Math.max(0.000006, Math.min(0.00009, 0.00006 / k));

const ease = (t: number): number => (t < 0.5 ? 4 * t * t * t : 1 - (-2 * t + 2) ** 3 / 2);

export const clampK = (k: number): number => Math.max(K_MIN, Math.min(K_MAX, k));

const homeK = (f: Frame): number =>
  clampK(Math.min(f.w / Math.max(1, f.bx[1] - f.bx[0]), f.h / Math.max(1, f.bx[3] - f.bx[2])) * 0.85);

export const fitCamera = (s: CamState, f: Frame): void => {
  s.cam.x = (f.bx[0] + f.bx[1]) / 2;
  s.cam.y = (f.bx[2] + f.bx[3]) / 2;
  s.cam.z = 0;
  s.cam.k = homeK(f);
};

export const basisOf = (c: Cam, w: number, h: number, ext: number): Basis3 => {
  const cy = Math.cos(c.yaw);
  const sy = Math.sin(c.yaw);
  const cp = Math.cos(c.pitch);
  const sp = Math.sin(c.pitch);
  const fx = sy * sp;
  const fy = cy * sp;
  const fz = cp;
  const r = Math.max(60, ext);
  return {
    px: c.x - fx * PD,
    py: c.y - fy * PD,
    pz: c.z - fz * PD,
    rx: cy,
    ry: -sy,
    rz: 0,
    ux: sy * cp,
    uy: cy * cp,
    uz: -sp,
    fx,
    fy,
    fz,
    dist: PD,
    near: PD - r,
    span: 2 * r,
    k: c.k,
    cx: w / 2,
    cy: h / 2,
  };
};

export const grab = (s: CamState): void => {
  s.fly = null;
};

export const orbit = (s: CamState, dx: number, dy: number): void => {
  s.cam.yaw += dx * 0.008 * (Math.cos(s.cam.pitch) < 0 ? -1 : 1);
  s.cam.pitch -= dy * 0.008;
};

export const wheelFactor = (deltaY: number, deltaMode: number, pageHeight: number): number => {
  if (!Number.isFinite(deltaY)) {
    return 1;
  }

  const pixels = deltaY * (deltaMode === 1 ? 16 : deltaMode === 2 ? Math.max(1, pageHeight) : 1);

  return Math.exp(-Math.max(-240, Math.min(240, pixels)) * 0.0015);
};

export const zoomAt = (s: CamState, px: number, py: number, w: number, h: number, factor: number, depth = PD): void => {
  if (!Number.isFinite(factor) || factor <= 0) {
    return;
  }

  const c = s.cam;
  const k = clampK(c.k * factor);
  if (k === c.k) {
    return;
  }

  const b = basisOf(c, w, h, 60);
  const d = Math.max(Number.isFinite(depth) ? depth : PD, PD * 0.05);
  // A translation in the screen plane preserves the anchor's perspective depth,
  // including at side-on pitches where intersecting a world XY plane fails.
  const delta = (d / PD) * (1 / c.k - 1 / k);
  const right = (px - w / 2) * delta;
  const down = (py - h / 2) * delta;

  c.x += b.rx * right + b.ux * down;
  c.y += b.ry * right + b.uy * down;
  c.z += b.rz * right + b.uz * down;
  c.k = k;
};

export const flyTo = (
  s: CamState,
  x: number,
  y: number,
  k: number | undefined,
  ms: number,
  now: number,
  z = 0,
): void => {
  const c = s.cam;
  if (ms <= 0) {
    Object.assign(c, { x, y, z, k: clampK(k ?? c.k) });
    s.fly = null;
    return;
  }

  s.fly = { x0: c.x, y0: c.y, z0: c.z, k0: c.k, x1: x, y1: y, z1: z, k1: clampK(k ?? c.k), t0: now, ms };
};

export const home = (s: CamState, f: Frame, ms: number, now: number): void => {
  const x = (f.bx[0] + f.bx[1]) / 2;
  const y = (f.bx[2] + f.bx[3]) / 2;
  flyTo(s, x, y, homeK(f), ms, now);
};

export const stepCam = (s: CamState, now: number, spin: boolean): void => {
  const dt = s.last === 0 ? 16.7 : Math.min(64, Math.max(0, now - s.last));
  s.last = now;

  const fl = s.fly;
  if (fl !== null) {
    const q = Math.min(1, (now - fl.t0) / fl.ms);
    const e = ease(q);
    s.cam.x = fl.x0 + (fl.x1 - fl.x0) * e;
    s.cam.y = fl.y0 + (fl.y1 - fl.y0) * e;
    s.cam.z = fl.z0 + (fl.z1 - fl.z0) * e;
    s.cam.k = Math.exp(Math.log(fl.k0) + (Math.log(fl.k1) - Math.log(fl.k0)) * e);
    if (q >= 1) {
      s.fly = null;
    }
  }

  if (s.drag) {
    s.sv = 0;
  }

  const target = spin && !s.drag ? spinRate(s.cam.k) : 0;
  s.sv += (target - s.sv) * (1 - 0.97 ** (dt / 16.67));
  if (target === 0 && s.sv < 1e-7) {
    s.sv = 0;
  }

  if (s.sv > 0) {
    s.cam.yaw += s.sv * dt;
  }
};

export const moving = (s: CamState): boolean => s.fly !== null || s.sv > 0;
