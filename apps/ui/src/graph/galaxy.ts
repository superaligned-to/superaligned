import { basisOf, fit, grab, home, makeCam, moving, orbit, setMode as setCameraMode, stepCam, zoomAt, type Frame } from "./galaxy-camera";
import type { Galaxy, GalaxyOpts, Target } from "./galaxy-types";
import { createGpuRenderer, type GpuGeometry, type GpuRenderer } from "./gpu";
import type { Basis3 } from "./graph-3d";
import { buildScene, geometry, pick, type Scene } from "./scene";
import type { GraphPayload } from "./types";
import { PALS, systemTheme } from "./galaxy-theme";

const basisUniform = (b: Basis3): Float32Array => new Float32Array([
  b.px, b.py, b.pz, b.dist, b.rx, b.ry, b.rz, b.near, b.ux, b.uy, b.uz, b.span, b.fx, b.fy, b.fz, b.k, b.cx, b.cy, 0, 0,
]);

export const createGalaxy = (gpuCanvas: HTMLCanvasElement, overlay: HTMLCanvasElement, opts: GalaxyOpts = {}): Galaxy => {
  const ctx = overlay.getContext("2d"), camera = makeCam();
  let scene: Scene | null = null, renderer: GpuRenderer | null = null, geo: GpuGeometry | null = null;
  let width = 0, height = 0, dpr = 1, dead = false, raf = 0, dirty = true, rotate = false;
  let selected: Target | null = null, drag: { x: number; y: number; distance: number } | null = null;
  let theme = systemTheme();
  const frame = (): Frame => ({ w: width, h: height, bx: scene?.bx ?? [-100, 100, -100, 100] });
  const basis = (): Basis3 => basisOf(camera.cam, width, height, scene?.ext ?? 100);
  const invalidate = (): void => { dirty = true; };
  const draw = (now: number): void => {
    raf = requestAnimationFrame(draw);
    if (dead || document.hidden || !ctx) return;
    const cameraChanged = stepCam(camera, frame(), now, rotate);
    if (!dirty && !cameraChanged && !moving(camera)) return;
    dirty = false;
    const sc = scene;
    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, width, height);
    if (sc) {
      const view = basis();
      geo ??= geometry(sc, PALS[theme], camera.cam.k);
      if (renderer) renderer.draw({ geometry: geo, camera: { mode: "3d", zMix: camera.zs, light: theme === "light", time: now, amplitude: 0, basis: basisUniform(view) } }, width, height);
      else {
        ctx.lineWidth = 1;
        for (let e = 0; e < sc.ea.length; e++) {
          const a = sc.ea[e], b = sc.eb[e], kind = sc.ek[e];
          if (a === undefined || b === undefined || kind === undefined) continue;
          const ax = sc.x[a], ay = sc.y[a], az = sc.z[a], bx = sc.x[b], by = sc.y[b], bz = sc.z[b], color = PALS[theme].k[kind];
          if (ax === undefined || ay === undefined || az === undefined || bx === undefined || by === undefined || bz === undefined || color === undefined) continue;
          const pa = projectPoint(view, ax, ay, az * camera.zs), pb = projectPoint(view, bx, by, bz * camera.zs);
          ctx.strokeStyle = color; ctx.beginPath(); ctx.moveTo(pa.x, pa.y); ctx.lineTo(pb.x, pb.y); ctx.stroke();
        }
        for (let i = 0; i < sc.n; i++) {
          const x = sc.x[i], y = sc.y[i], z = sc.z[i], category = sc.cat[i], importance = sc.imp[i];
          const color = category === undefined ? undefined : PALS[theme].c[category];
          if (x === undefined || y === undefined || z === undefined || importance === undefined || color === undefined) continue;
          const p = projectPoint(view, x, y, z * camera.zs);
          ctx.fillStyle = color; ctx.beginPath(); ctx.arc(p.x, p.y, Math.max(1.5, (2.2 + importance * 1.6) * p.s), 0, Math.PI * 2); ctx.fill();
        }
      }
      const sel = selected?.kind === "node" ? sc.idx.get(selected.id) : undefined;
      if (sel !== undefined) {
        const x = sc.x[sel], y = sc.y[sel], z = sc.z[sel];
        if (x !== undefined && y !== undefined && z !== undefined) {
          const p = projectPoint(view, x, y, z * camera.zs);
          ctx.strokeStyle = PALS[theme].fg; ctx.lineWidth = 2; ctx.beginPath(); ctx.arc(p.x, p.y, 8, 0, Math.PI * 2); ctx.stroke();
        }
      }
    }
  };
  const projectPoint = (b: Basis3, x: number, y: number, z: number) => {
    const relX = x - b.px, relY = y - b.py, relZ = z - b.pz, d = relX * b.fx + relY * b.fy + relZ * b.fz;
    const s = b.dist * b.k / Math.max(d, b.dist * 0.05);
    return { x: b.cx + (relX * b.rx + relY * b.ry + relZ * b.rz) * s, y: b.cy + (relX * b.ux + relY * b.uy + relZ * b.uz) * s, s };
  };
  const point = (e: PointerEvent | WheelEvent) => { const r = overlay.getBoundingClientRect(); return { x: e.clientX - r.left, y: e.clientY - r.top }; };
  const down = (e: PointerEvent): void => { grab(camera); camera.drag = true; drag = { x: e.clientX, y: e.clientY, distance: 0 }; overlay.setPointerCapture?.(e.pointerId); };
  const move = (e: PointerEvent): void => {
    if (!drag) return;
    const dx = e.clientX - drag.x, dy = e.clientY - drag.y; drag.x = e.clientX; drag.y = e.clientY; drag.distance += Math.abs(dx) + Math.abs(dy); orbit(camera, dx, dy); invalidate();
  };
  const selectAt = (e: PointerEvent): void => { camera.drag = false; const start = drag; drag = null; if (!start || start.distance > 4 || !scene) return; const p = point(e); selected = pick(scene, basis(), camera.zs, p.x, p.y); opts.onSelect?.(selected); invalidate(); };
  const wheel = (e: WheelEvent): void => { e.preventDefault(); const p = point(e); zoomAt(camera, p.x, p.y, width, height, Math.exp(-e.deltaY * 0.0015)); geo = null; invalidate(); };
  overlay.addEventListener("pointerdown", down); overlay.addEventListener("pointermove", move); overlay.addEventListener("pointerup", selectAt); overlay.addEventListener("wheel", wheel, { passive: false });
  gpuCanvas.hidden = true;
  void createGpuRenderer(gpuCanvas).then((next) => { if (dead) next?.destroy(); else { renderer = next; gpuCanvas.hidden = next === null; invalidate(); } });
  raf = requestAnimationFrame(draw);
  return {
    load(payload: GraphPayload): void { scene = buildScene(payload); selected = null; fit(camera, frame()); geo = null; invalidate(); },
    setMode(mode): void { setCameraMode(camera, mode === "3d", frame(), performance.now()); invalidate(); },
    home(): void { home(camera, frame(), 900, performance.now()); invalidate(); },
    setAutoRotate(on): void { rotate = on; invalidate(); },
    select(target): void { selected = target; invalidate(); },
    resize(w, h): void { width = w; height = h; dpr = Math.min(2, window.devicePixelRatio || 1); for (const c of [gpuCanvas, overlay]) { c.width = Math.round(w * dpr); c.height = Math.round(h * dpr); } invalidate(); },
    destroy(): void { dead = true; cancelAnimationFrame(raf); overlay.removeEventListener("pointerdown", down); overlay.removeEventListener("pointermove", move); overlay.removeEventListener("pointerup", selectAt); overlay.removeEventListener("wheel", wheel); renderer?.destroy(); renderer = null; },
  };
};
