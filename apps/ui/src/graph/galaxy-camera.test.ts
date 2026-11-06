import { describe, expect, it } from "vitest";
import { enter3, makeCam, orbit, zoomAt } from "./galaxy-camera";

const frame = { w: 1000, h: 800, bx: [-500, 500, -300, 300] as const };

describe("the 3D camera", () => {
  it("orbits on drag by changing yaw and pitch", () => {
    const state = makeCam();
    enter3(state, frame, 0);
    const before = { yaw: state.cam.yaw, pitch: state.cam.pitch };
    orbit(state, 40, -20);
    expect(state.cam.yaw).not.toBe(before.yaw);
    expect(state.cam.pitch).not.toBe(before.pitch);
    expect(state.m3).toBe(true);
  });

  it("zooms by the wheel factor and clamps to the camera range", () => {
    const state = makeCam();
    enter3(state, frame, 0);
    const before = state.cam.k;
    zoomAt(state, 500, 400, frame.w, frame.h, 1.5);
    expect(state.cam.k).toBeCloseTo(before * 1.5);
    zoomAt(state, 500, 400, frame.w, frame.h, 1000);
    expect(state.cam.k).toBe(8);
  });
});
