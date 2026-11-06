import { describe, expect, it, type Mock, vi } from "vitest";
import type { Cluster } from "./cluster-layout.ts";
import { basisOf, makeCam } from "./galaxy-camera.ts";
import { drawOverlay, type OverlayContext } from "./galaxy-overlay.ts";
import { PALS } from "./galaxy-theme.ts";
import type { Basis3 } from "./graph-3d.ts";
import type { Scene } from "./scene.ts";

const cluster = (id: number, name: string, x: number, y: number, R: number, n: number): Cluster => ({
  id,
  name,
  x,
  y,
  R,
  n,
  sub: "other",
  parent: -1,
  r0: 0,
  h: 0,
  sectors: [],
});

const sceneFor = (clusters: Cluster[] = []): Scene => ({
  rev: 1,
  n: 1,
  ids: ["memory"],
  idx: new Map([["memory", 0]]),
  x: new Float32Array([-60]),
  y: new Float32Array([-60]),
  z: new Float32Array([0]),
  cat: new Uint8Array([0]),
  imp: new Float32Array([1]),
  clu: new Int32Array([0]),
  ea: new Int32Array(),
  eb: new Int32Array(),
  ek: new Uint8Array(),
  labels: ["Memory detail"],
  labelOrder: new Uint32Array([0]),
  entities: new Map(),
  clusters,
  ext: 1000,
  bx: [-500, 500, -400, 400],
});

interface OverlayCalls {
  save: Mock<OverlayContext["save"]>;
  restore: Mock<OverlayContext["restore"]>;
  beginPath: Mock<OverlayContext["beginPath"]>;
  rect: Mock<OverlayContext["rect"]>;
  clip: Mock<() => void>;
  setLineDash: Mock<OverlayContext["setLineDash"]>;
  arc: Mock<OverlayContext["arc"]>;
  stroke: Mock<() => void>;
  fill: Mock<() => void>;
  moveTo: Mock<OverlayContext["moveTo"]>;
  lineTo: Mock<OverlayContext["lineTo"]>;
  fillRect: Mock<OverlayContext["fillRect"]>;
  fillText: Mock<OverlayContext["fillText"]>;
  strokeText: Mock<OverlayContext["strokeText"]>;
  measureText: Mock<OverlayContext["measureText"]>;
}

const context = (): { calls: OverlayCalls; ctx: OverlayContext } => {
  const calls: OverlayCalls = {
    save: vi.fn<OverlayContext["save"]>(),
    restore: vi.fn<OverlayContext["restore"]>(),
    beginPath: vi.fn<OverlayContext["beginPath"]>(),
    rect: vi.fn<OverlayContext["rect"]>(),
    clip: vi.fn<() => void>(),
    setLineDash: vi.fn<OverlayContext["setLineDash"]>(),
    arc: vi.fn<OverlayContext["arc"]>(),
    stroke: vi.fn<() => void>(),
    fill: vi.fn<() => void>(),
    moveTo: vi.fn<OverlayContext["moveTo"]>(),
    lineTo: vi.fn<OverlayContext["lineTo"]>(),
    fillRect: vi.fn<OverlayContext["fillRect"]>(),
    fillText: vi.fn<OverlayContext["fillText"]>(),
    strokeText: vi.fn<OverlayContext["strokeText"]>(),
    measureText: vi.fn<OverlayContext["measureText"]>((text) => ({
      width: text.length * 7,
      actualBoundingBoxAscent: 0,
      actualBoundingBoxDescent: 0,
      actualBoundingBoxLeft: 0,
      actualBoundingBoxRight: 0,
      fontBoundingBoxAscent: 0,
      fontBoundingBoxDescent: 0,
      emHeightAscent: 0,
      emHeightDescent: 0,
      hangingBaseline: 0,
      alphabeticBaseline: 0,
      ideographicBaseline: 0,
    })),
  };
  const ctx: OverlayContext = {
    ...calls,
    strokeStyle: "#000000",
    fillStyle: "#000000",
    globalAlpha: 1,
    lineWidth: 1,
    lineCap: "butt",
    lineJoin: "miter",
    textAlign: "start",
    textBaseline: "alphabetic",
    font: "10px sans-serif",
  };

  return { calls, ctx };
};

const view = (k: number, width = 1440, height = 900): Basis3 => {
  const camera = makeCam();
  camera.cam.k = k;
  camera.cam.yaw = camera.cam.pitch = 0;

  return basisOf(camera.cam, width, height, 1000);
};

const draw = (scene: Scene, k: number, labelsVisible = true, width = 1440, height = 900): OverlayCalls => {
  const { ctx, calls } = context();
  drawOverlay({
    ctx,
    scene,
    width,
    height,
    basis: view(k, width, height),
    theme: PALS.dark,
    selected: null,
    hover: null,
    matches: [],
    trails: [],
    now: 0,
    reducedMotion: true,
    labelsVisible,
  });

  return calls;
};

const texts = (calls: Pick<OverlayCalls, "fillText">): string[] => calls.fillText.mock.calls.map(([text]) => text);

describe("galaxy label visibility", () => {
  it("skips all label preparation and text while retaining paths, selected rings and match highlights", () => {
    const hub = cluster(0, "Hub", 100, 0, 100, 10);
    Object.defineProperty(hub, "name", {
      get: () => {
        throw new Error("Hidden label name read");
      },
    });
    Object.defineProperty(hub, "n", {
      get: () => {
        throw new Error("Hidden label count read");
      },
    });
    const scene = sceneFor([hub]);
    Object.defineProperty(scene, "labels", {
      get: () => {
        throw new Error("Hidden memory labels read");
      },
    });
    Object.defineProperty(scene, "labelOrder", {
      get: () => {
        throw new Error("Hidden memory label order read");
      },
    });
    scene.entities.set("entity:hub", 0);
    const { ctx, calls } = context();
    drawOverlay({
      ctx,
      scene,
      width: 1440,
      height: 900,
      basis: view(1),
      theme: PALS.dark,
      selected: { kind: "cluster", id: 0 },
      hover: { kind: "node", id: "memory" },
      matches: ["memory"],
      trails: [
        {
          id: "trail",
          kind: "past",
          color: "#ffffff",
          t0: 0,
          instant: true,
          sel: ["memory"],
          steps: [{ id: "memory", from: "entity:hub", hop: 1 }],
        },
      ],
      now: 0,
      reducedMotion: true,
      labelsVisible: false,
    });

    expect(calls.measureText).not.toHaveBeenCalled();
    expect(calls.fillText).not.toHaveBeenCalled();
    expect(calls.strokeText).not.toHaveBeenCalled();
    expect(calls.lineTo).toHaveBeenCalled();
    expect(calls.arc.mock.calls.length).toBeGreaterThanOrEqual(4);
    expect(calls.fill).toHaveBeenCalled();
    expect(calls.stroke).toHaveBeenCalled();
  });

  it("restores labels on the same scene and view after hiding them", () => {
    const scene = sceneFor([cluster(0, "Hub", 0, 0, 100, 10)]);
    const basis = view(1);
    const before = { ...basis };
    const { ctx, calls } = context();
    const args = {
      ctx,
      scene,
      width: 1440,
      height: 900,
      basis,
      theme: PALS.dark,
      selected: null,
      hover: null,
      matches: [],
      trails: [],
      now: 0,
      reducedMotion: true,
    };

    drawOverlay({ ...args, labelsVisible: false });
    expect(calls.fillText).not.toHaveBeenCalled();
    drawOverlay({ ...args, labelsVisible: true });
    expect(texts(calls)).toContain("Hub");
    expect(basis).toEqual(before);
  });

  it("adds smaller clusters, counts and then memory text as projected detail increases", () => {
    const scene = sceneFor([
      cluster(0, "Largest", -100, 0, 400, 100),
      cluster(1, "Medium", 0, 100, 100, 10),
      cluster(2, "Smallest", 50, -70, 25, 1),
    ]);

    expect(texts(draw(scene, 0.1))).toEqual(["Largest"]);
    const middle = texts(draw(scene, 0.5));
    expect(middle).toContain("Largest");
    expect(middle).toContain("Medium");
    expect(middle).toContain("100 memories");
    expect(middle).not.toContain("Smallest");
    expect(middle).not.toContain("Memory detail");
    const close = texts(draw(scene, 1.5));
    expect(close).toContain("Smallest");
    expect(close).toContain("Memory detail");
  });

  it.each([
    [1440, 900],
    [390, 844],
  ])("never measures or paints labels outside a %sx%s viewport", (width, height) => {
    const scene = sceneFor([
      cluster(0, "Visible", 0, 0, 100, 10),
      cluster(1, "Offscreen right", width / 2 + 1, 0, 500, 100),
      cluster(2, "Offscreen below", 0, height / 2 + 1, 500, 100),
      cluster(3, "Offscreen left", -width / 2 - 1, 0, 500, 100),
      cluster(4, "Offscreen above", 0, -height / 2 - 1, 500, 100),
    ]);
    scene.x[0] = width / 2 + 1;
    const calls = draw(scene, 1, true, width, height);

    expect(texts(calls)).toContain("Visible");
    expect(
      calls.measureText.mock.calls.every(([text]) => !text.startsWith("Offscreen") && text !== "Memory detail"),
    ).toBe(true);
    for (const [x, y, w, h] of calls.fillRect.mock.calls) {
      expect(x).toBeGreaterThanOrEqual(0);
      expect(y).toBeGreaterThanOrEqual(0);
      expect(x + w).toBeLessThanOrEqual(width);
      expect(y + h).toBeLessThanOrEqual(height);
    }
  });

  it("keeps selected and hovered labels ahead of overview LOD", () => {
    const scene = sceneFor([cluster(0, "Tiny focused hub", 100, 0, 5, 1)]);
    scene.x[0] = -100;
    const { ctx, calls } = context();
    drawOverlay({
      ctx,
      scene,
      width: 1440,
      height: 900,
      basis: view(0.3),
      theme: PALS.dark,
      selected: { kind: "node", id: "memory" },
      hover: { kind: "cluster", id: 0 },
      matches: [],
      trails: [],
      now: 0,
      reducedMotion: true,
      labelsVisible: true,
    });

    expect(texts(calls)).toContain("Memory detail");
    expect(texts(calls)).toContain("Tiny focused hub");
  });

  it.each([
    [1440, 900, 8],
    [390, 844, 2],
  ])("bounds far-view density for a %sx%s viewport", (width, height, maximum) => {
    const clusters = Array.from({ length: 100 }, (_, id) =>
      cluster(id, `Hub ${id}`, ((id % 10) - 4.5) * width * 0.8, (Math.floor(id / 10) - 4.5) * height * 0.8, 400, 100),
    );
    const calls = draw(sceneFor(clusters), 0.1, true, width, height);

    expect(texts(calls).length).toBeGreaterThan(0);
    expect(texts(calls).length).toBeLessThanOrEqual(maximum);
  });
});
