import { describe, expect, it } from "vitest";
import {
  basisOf,
  fitCamera,
  flyTo,
  home,
  K_MAX,
  K_MIN,
  makeCam,
  orbit,
  PD,
  stepCam,
  wheelFactor,
  zoomAt,
} from "./galaxy-camera.ts";
import { project } from "./graph-3d.ts";

const frame = { w: 1000, h: 800, bx: [-500, 500, -300, 300] as const };

describe("the 3D camera", () => {
  it("starts in the 3D orbit view without a mode transition", () => {
    const state = makeCam();
    expect(state.cam.yaw).toBe(0.45);
    expect(state.cam.pitch).toBe(0.62);
    expect(state.fly).toBeNull();
  });

  it("orbits on drag by changing yaw and pitch", () => {
    const state = makeCam();
    const before = { yaw: state.cam.yaw, pitch: state.cam.pitch };
    orbit(state, 40, -20);
    expect(state.cam.yaw).not.toBe(before.yaw);
    expect(state.cam.pitch).not.toBe(before.pitch);
  });

  it("zooms by the wheel factor and clamps to the camera range", () => {
    const state = makeCam();
    const before = state.cam.k;
    zoomAt(state, 500, 400, frame.w, frame.h, 1.5);
    expect(state.cam.k).toBeCloseTo(before * 1.5);
    zoomAt(state, 500, 400, frame.w, frame.h, 1000);
    expect(state.cam.k).toBe(8);
  });

  it.each([
    [0, 0, 0],
    [0.73, 0.92, 850],
    [-1.2, Math.PI / 2, -620],
    [2.1, -1.5, 1400],
  ])("keeps the pointer ray anchored at depth for yaw %s, pitch %s", (yaw, pitch, z) => {
    const state = makeCam();
    Object.assign(state.cam, { x: 320, y: -180, z: 240, k: 0.8, yaw, pitch });
    const b = basisOf(state.cam, frame.w, frame.h, 3000);
    const point = { x: 540, y: -230, z };
    const before = project(b, point.x, point.y, point.z);
    zoomAt(state, before.x, before.y, frame.w, frame.h, 1.8, before.d);
    const after = project(basisOf(state.cam, frame.w, frame.h, 3000), point.x, point.y, point.z);
    expect(after.x).toBeCloseTo(before.x, 8);
    expect(after.y).toBeCloseTo(before.y, 8);
    expect(after.d).toBeCloseTo(before.d, 8);
  });

  it("anchors the camera-facing target plane when no node was hit", () => {
    const state = makeCam();
    Object.assign(state.cam, { x: -75, y: 30, z: 190, k: 0.65, yaw: 0.9, pitch: Math.PI / 2 });
    const b = basisOf(state.cam, frame.w, frame.h, 3000);
    const px = 760,
      py = 260;
    const rx = (px - frame.w / 2) / state.cam.k,
      uy = (py - frame.h / 2) / state.cam.k;
    const point = {
      x: state.cam.x + b.rx * rx + b.ux * uy,
      y: state.cam.y + b.ry * rx + b.uy * uy,
      z: state.cam.z + b.rz * rx + b.uz * uy,
    };
    zoomAt(state, px, py, frame.w, frame.h, 0.4);
    const after = project(basisOf(state.cam, frame.w, frame.h, 3000), point.x, point.y, point.z);
    expect(after.x).toBeCloseTo(px, 8);
    expect(after.y).toBeCloseTo(py, 8);
    expect(after.d).toBeCloseTo(PD, 8);
  });

  it("uses the clamped scale for anchoring at both zoom limits", () => {
    const state = makeCam();
    Object.assign(state.cam, { k: 1, yaw: 0.6, pitch: 1.3, z: 120 });
    const point = { x: 90, y: -50, z: 400 };
    for (const [factor, expected] of [
      [1e9, K_MAX],
      [1e-9, K_MIN],
      [0.1, K_MIN],
    ] as const) {
      const before = project(basisOf(state.cam, frame.w, frame.h, 2000), point.x, point.y, point.z);
      zoomAt(state, before.x, before.y, frame.w, frame.h, factor, before.d);
      const after = project(basisOf(state.cam, frame.w, frame.h, 2000), point.x, point.y, point.z);
      expect(state.cam.k).toBe(expected);
      expect(after.x).toBeCloseTo(before.x, 8);
      expect(after.y).toBeCloseTo(before.y, 8);
    }
  });

  it("normalizes pixel, line and page wheel units while keeping large deltas bounded", () => {
    expect(wheelFactor(48, 0, 800)).toBeCloseTo(wheelFactor(3, 1, 800));
    expect(wheelFactor(80, 0, 800)).toBeCloseTo(wheelFactor(0.1, 2, 800));
    expect(wheelFactor(1e6, 0, 800)).toBeGreaterThan(0.5);
    expect(wheelFactor(Number.NaN, 0, 800)).toBe(1);
  });

  it("fits and returns home without losing the orbit orientation", () => {
    const state = makeCam();
    Object.assign(state.cam, { x: 90, y: -60, z: 420, yaw: 1.2, pitch: -0.8 });
    fitCamera(state, frame);
    expect(state.cam).toEqual({ x: 0, y: 0, z: 0, k: 0.85, yaw: 1.2, pitch: -0.8 });

    flyTo(state, 150, -220, 2, 0, 0, 340);
    home(state, frame, 900, 10);
    stepCam(state, 910, false);
    expect(state.cam.x).toBeCloseTo(0);
    expect(state.cam.y).toBeCloseTo(0);
    expect(state.cam.z).toBeCloseTo(0);
    expect(state.cam.k).toBeCloseTo(0.85);
    expect(state.cam.yaw).toBe(1.2);
    expect(state.cam.pitch).toBe(-0.8);
  });
});
