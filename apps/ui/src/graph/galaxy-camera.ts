import { project, type Basis3, type Proj } from "./graph-3d";
type Preset = "top" | "iso" | "side" | "under";

export const PD = 4200;
export const K_MIN = 0.01;
export const K_MAX = 8;

export interface Cam {
  x: number;
  y: number;
  k: number;
  yaw: number;
  pitch: number;
}

export interface Fly {
  x0: number;
  y0: number;
  k0: number;
  x1: number;
  y1: number;
  k1: number;
  t0: number;
  ms: number;
}

export interface Tilt {
  y0: number;
  p0: number;
  y1: number;
  p1: number;
  t0: number;
  ms: number;
}

export interface CamState {
  cam: Cam;
  zs: number;
  zt: number;
  m3: boolean;
  back: boolean;
  drag: boolean;
  fly: Fly | null;
  tilt: Tilt | null;
  sv: number;
  last: number;
}

export interface Frame {
  w: number;
  h: number;
  bx: readonly [number, number, number, number];
}

export const makeCam = (): CamState => ({
  cam: { x: 0, y: 0, k: 1, yaw: 0, pitch: 0 },
  zs: 0,
  zt: 0,
  m3: false,
  back: false,
  drag: false,
  fly: null,
  tilt: null,
  sv: 0,
  last: 0,
});

export const spinRate = (k: number): number => Math.max(0.000006, Math.min(0.00009, 0.00006 / k));

export const ease = (t: number): number => (t < 0.5 ? 4 * t * t * t : 1 - Math.pow(-2 * t + 2, 3) / 2);

export const wrap = (a: number): number => ((((a + Math.PI) % (2 * Math.PI)) + 2 * Math.PI) % (2 * Math.PI)) - Math.PI;

export const clampK = (k: number): number => Math.max(K_MIN, Math.min(K_MAX, k));

export const homeK = (f: Frame, m3: boolean): number =>
  Math.min(f.w / Math.max(1, f.bx[1] - f.bx[0]), f.h / Math.max(1, f.bx[3] - f.bx[2])) * (m3 ? 0.85 : 1.05);

export const center = (f: Frame): [number, number] => [(f.bx[0] + f.bx[1]) / 2, (f.bx[2] + f.bx[3]) / 2];

export const fit = (s: CamState, f: Frame): void => {
  const [x, y] = center(f);
  s.cam.x = x;
  s.cam.y = y;
  s.cam.k = homeK(f, s.m3);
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
    pz: -fz * PD,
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

export const projectPt = (b: Basis3, zs: number, x: number, y: number, z: number): Proj => project(b, x, y, z * zs);

export const unproject2 = (c: Cam, w: number, h: number, px: number, py: number): [number, number] => [
  (px - w / 2) / c.k + c.x,
  (py - h / 2) / c.k + c.y,
];

export const grab = (s: CamState): void => {
  s.fly = null;
  s.tilt = null;
};

export const orbit = (s: CamState, dx: number, dy: number): void => {
  s.tilt = null;
  s.cam.yaw += dx * 0.008 * (Math.cos(s.cam.pitch) < 0 ? -1 : 1);
  s.cam.pitch -= dy * 0.008;
};

export const turn = (s: CamState, dyaw: number, dpitch: number): void => {
  s.tilt = null;
  s.cam.yaw += dyaw;
  s.cam.pitch += dpitch;
};

export const pan = (s: CamState, dx: number, dy: number): void => {
  s.cam.x -= dx / s.cam.k;
  s.cam.y -= dy / s.cam.k;
};

export const zoomAt = (s: CamState, px: number, py: number, w: number, h: number, factor: number): void => {
  const c = s.cam;
  const k = clampK(c.k * factor);
  if (s.m3) {
    c.k = k;
    return;
  }
  const mx = (px - w / 2) / c.k + c.x;
  const my = (py - h / 2) / c.k + c.y;
  c.k = k;
  c.x = mx - (px - w / 2) / k;
  c.y = my - (py - h / 2) / k;
};

export const flyTo = (s: CamState, x: number, y: number, k: number | undefined, ms: number, now: number): void => {
  const c = s.cam;
  s.fly = { x0: c.x, y0: c.y, k0: c.k, x1: x, y1: y, k1: clampK(k ?? c.k), t0: now, ms };
};

export const viewTo = (s: CamState, yaw: number, pitch: number, ms: number, now: number): void => {
  const c = s.cam;
  s.tilt = {
    y0: c.yaw,
    p0: c.pitch,
    y1: c.yaw + wrap(yaw - c.yaw),
    p1: c.pitch + wrap(pitch - c.pitch),
    t0: now,
    ms,
  };
};

export const home = (s: CamState, f: Frame, ms: number, now: number): void => {
  const [x, y] = center(f);
  flyTo(s, x, y, homeK(f, s.m3), ms, now);
};

export const enter3 = (s: CamState, f: Frame, now: number): void => {
  if (s.m3 && !s.back) return;
  s.m3 = true;
  s.back = false;
  if (s.zs === 0) {
    s.cam.yaw = 0;
    s.cam.pitch = 0;
  }
  s.zt = 1;
  viewTo(s, 0.45, 0.62, 1400, now);
  const [x, y] = center(f);
  flyTo(s, x, y, Math.min(s.cam.k, homeK(f, true)), 1200, now);
};

export const leave3 = (s: CamState, now: number): void => {
  if (!s.m3 || s.back) return;
  s.zt = 0;
  s.back = true;
  viewTo(s, 0, 0, 1000, now);
};

export const setMode = (s: CamState, m3: boolean, f: Frame, now: number): void => (m3 ? enter3(s, f, now) : leave3(s, now));

const PRESET: Record<Preset, number> = { top: 0, iso: 1, side: 1.5, under: -1.1 };

export const preset = (s: CamState, p: Preset, f: Frame, now: number): void => {
  if (!s.m3 || s.back) enter3(s, f, now);
  const yaw = p === "iso" ? 0.5 : s.cam.yaw;
  viewTo(s, yaw, PRESET[p], 900, now);
};

export const focusBox = (
  s: CamState,
  f: Frame,
  x0: number,
  x1: number,
  y0: number,
  y1: number,
  ms: number,
  now: number,
): void => {
  const k = Math.max(0.05, Math.min(2.2, Math.min((f.w * 0.5) / (x1 - x0 + 80), (f.h * 0.6) / (y1 - y0 + 80))));
  flyTo(s, (x0 + x1) / 2, (y0 + y1) / 2, k, ms, now);
};

export const stepCam = (s: CamState, f: Frame, now: number, spin: boolean): boolean => {
  const dt = s.last === 0 ? 16.7 : Math.min(64, Math.max(0, now - s.last));
  s.last = now;
  let ch = false;
  if (s.back && s.zs === 0 && s.tilt === null) {
    s.m3 = false;
    s.back = false;
    home(s, f, 500, now);
    ch = true;
  }
  if (s.zs !== s.zt) {
    s.zs += (s.zt - s.zs) * (1 - Math.pow(0.9, dt / 16.67));
    if (Math.abs(s.zt - s.zs) < 0.004) s.zs = s.zt;
    ch = true;
  }
  const fl = s.fly;
  if (fl !== null) {
    const q = Math.min(1, (now - fl.t0) / fl.ms);
    const e = ease(q);
    s.cam.x = fl.x0 + (fl.x1 - fl.x0) * e;
    s.cam.y = fl.y0 + (fl.y1 - fl.y0) * e;
    s.cam.k = Math.exp(Math.log(fl.k0) + (Math.log(fl.k1) - Math.log(fl.k0)) * e);
    if (q >= 1) s.fly = null;
    ch = true;
  }
  const t = s.tilt;
  if (t !== null) {
    const q = Math.min(1, (now - t.t0) / t.ms);
    const e = ease(q);
    s.cam.yaw = t.y0 + (t.y1 - t.y0) * e;
    s.cam.pitch = t.p0 + (t.p1 - t.p0) * e;
    if (q >= 1) s.tilt = null;
    ch = true;
  }
  if (s.drag || s.tilt !== null) s.sv = 0;
  const target = s.m3 && spin && !s.drag && s.tilt === null ? spinRate(s.cam.k) : 0;
  s.sv += (target - s.sv) * (1 - Math.pow(0.97, dt / 16.67));
  if (target === 0 && s.sv < 1e-7) s.sv = 0;
  if (s.sv > 0) {
    s.cam.yaw += s.sv * dt;
    ch = true;
  }
  return ch;
};

export const moving = (s: CamState): boolean => s.fly !== null || s.tilt !== null || s.zs !== s.zt || s.back || s.sv > 0;
