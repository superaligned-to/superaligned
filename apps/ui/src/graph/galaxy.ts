import {
  basisOf,
  clampK,
  type Frame,
  fitCamera,
  flyTo,
  grab,
  home,
  makeCam,
  moving,
  orbit,
  PD,
  stepCam,
  wheelFactor,
  zoomAt,
} from "./galaxy-camera.ts";
import { drawOverlay } from "./galaxy-overlay.ts";
import { PALS, systemTheme } from "./galaxy-theme.ts";
import type { Galaxy, GalaxyOpts, Target, Trail } from "./galaxy-types.ts";
import { createGpuRenderer, type GpuGeometry, type GpuRenderer } from "./gpu.ts";
import { type Basis3, project } from "./graph-3d.ts";
import type { GraphPayload } from "./payload.ts";
import { buildScene, edgeCut, geometry, nodeRadius, pick, type Scene } from "./scene.ts";

const basisUniform = (b: Basis3, out: Float32Array): Float32Array => {
  out[0] = b.px;
  out[1] = b.py;
  out[2] = b.pz;
  out[3] = b.dist;
  out[4] = b.rx;
  out[5] = b.ry;
  out[6] = b.rz;
  out[7] = b.near;
  out[8] = b.ux;
  out[9] = b.uy;
  out[10] = b.uz;
  out[11] = b.span;
  out[12] = b.fx;
  out[13] = b.fy;
  out[14] = b.fz;
  out[15] = b.k;
  out[16] = b.cx;
  out[17] = b.cy;

  return out;
};

export const createGalaxy = (
  gpuCanvas: HTMLCanvasElement,
  overlay: HTMLCanvasElement,
  opts: GalaxyOpts = {},
): Galaxy => {
  const ctx = overlay.getContext("2d");
  const camera = makeCam();
  let scene: Scene | null = null;
  let renderer: GpuRenderer | null = null;
  let geo: GpuGeometry | null = null;
  let width = 0;
  let height = 0;
  let dpr = 1;
  let dead = false;
  let raf = 0;
  let rotate = false;
  let fitted = false;
  let selected: Target | null = null;
  let hover: Target | null = null;
  let labelsVisible = true;
  let drag: { x: number; y: number; distance: number; pointer: number } | null = null;
  let pointer: { x: number; y: number } | null = null;
  let pendingHover = false;
  let trails: readonly Trail[] = [];
  let matches: readonly string[] = [];
  let expiryTimer: number | undefined;
  let theme = systemTheme();
  const colors = window.matchMedia("(prefers-color-scheme: dark)");
  const motion = window.matchMedia("(prefers-reduced-motion: reduce)");
  let reducedMotion = motion.matches;
  const uniform = new Float32Array(20);

  const frame = (): Frame => ({ w: width, h: height, bx: scene?.bx ?? [-100, 100, -100, 100] });

  const basis = (): Basis3 => basisOf(camera.cam, width, height, scene?.ext ?? 100);

  const invalidate = (): void => {
    if (!dead && !raf && !document.hidden) {
      raf = requestAnimationFrame(draw);
    }
  };

  const scheduleExpiry = (): void => {
    clearTimeout(expiryTimer);
    expiryTimer = undefined;

    const now = performance.now();
    let next = Infinity;

    for (const trail of trails) {
      if (trail.kind === "live" && trail.t0 + 15000 > now) {
        next = Math.min(next, trail.t0 + 15000);
      }
    }

    if (Number.isFinite(next)) {
      expiryTimer = window.setTimeout(
        () => {
          invalidate();
          scheduleExpiry();
        },
        Math.max(1, next - now + 1),
      );
    }
  };

  const draw = (now: number): void => {
    raf = 0;
    if (dead || document.hidden || !ctx || width <= 0 || height <= 0) {
      return;
    }

    stepCam(camera, now, rotate && !reducedMotion);

    const sc = scene;
    const view = basis();
    const pal = PALS[theme];

    if (pendingHover && !drag) {
      hover = pointer && sc ? pick(sc, view, pointer.x, pointer.y) : null;
      pendingHover = false;
      overlay.style.cursor = hover ? "pointer" : "grab";
    }

    ctx.setTransform(dpr, 0, 0, dpr, 0, 0);
    ctx.clearRect(0, 0, width, height);

    let trailsBusy = false;

    if (sc) {
      const key = `${sc.rev}:${Math.round(Math.log2(Math.max(0.01, camera.cam.k)))}:${pal.dark}`;

      if (!geo || geo.key !== key) {
        geo = geometry(sc, pal, camera.cam.k);
      }

      if (renderer) {
        renderer.draw({ geometry: geo, camera: { basis: basisUniform(view, uniform) } }, width, height);
      } else {
        const cut = edgeCut(camera.cam.k);

        ctx.save();
        ctx.beginPath();
        ctx.rect(0, 0, width, height);
        ctx.clip();
        ctx.lineWidth = 1;

        for (let e = 0; e < sc.ea.length; e++) {
          const a = sc.ea[e];
          const b = sc.eb[e];
          const kind = sc.ek[e];

          if (a === undefined || b === undefined || kind === undefined) {
            continue;
          }

          const ax = sc.x[a];
          const ay = sc.y[a];
          const az = sc.z[a];
          const bx = sc.x[b];
          const by = sc.y[b];
          const bz = sc.z[b];
          const color = pal.k[kind];

          if (
            ax === undefined ||
            ay === undefined ||
            az === undefined ||
            bx === undefined ||
            by === undefined ||
            bz === undefined ||
            color === undefined
          ) {
            continue;
          }
          if (Math.hypot(ax - bx, ay - by, az - bz) > (kind === 3 ? cut * 0.5 : cut)) {
            continue;
          }

          const pa = project(view, ax, ay, az);
          const pb = project(view, bx, by, bz);

          if (pa.d <= PD * 0.05 || pb.d <= PD * 0.05) {
            continue;
          }
          if (
            Math.max(pa.x, pb.x) < 0 ||
            Math.min(pa.x, pb.x) > width ||
            Math.max(pa.y, pb.y) < 0 ||
            Math.min(pa.y, pb.y) > height
          ) {
            continue;
          }

          ctx.globalAlpha = kind === 3 ? 0.08 : 0.5;
          ctx.strokeStyle = color;
          ctx.beginPath();
          ctx.moveTo(pa.x, pa.y);
          ctx.lineTo(pb.x, pb.y);
          ctx.stroke();
        }

        ctx.globalAlpha = 1;

        for (let i = 0; i < sc.n; i++) {
          const x = sc.x[i];
          const y = sc.y[i];
          const z = sc.z[i];
          const category = sc.cat[i];
          const importance = sc.imp[i];
          const color = category === undefined ? undefined : pal.c[category];

          if (
            x === undefined ||
            y === undefined ||
            z === undefined ||
            importance === undefined ||
            color === undefined
          ) {
            continue;
          }

          const p = project(view, x, y, z);
          const r = Math.max(1.5, nodeRadius(importance) * p.s);

          if (p.d <= PD * 0.05 || p.x < -r || p.x > width + r || p.y < -r || p.y > height + r) {
            continue;
          }

          ctx.fillStyle = color;
          ctx.beginPath();
          ctx.arc(p.x, p.y, r, 0, Math.PI * 2);
          ctx.fill();
        }

        ctx.restore();
      }

      trailsBusy = drawOverlay({
        ctx,
        width,
        height,
        scene: sc,
        basis: view,
        theme: pal,
        selected,
        hover,
        matches,
        trails,
        now,
        reducedMotion,
        labelsVisible,
      });
    }

    if (moving(camera) || (rotate && !reducedMotion) || trailsBusy) {
      invalidate();
    }
  };

  const point = (e: PointerEvent | WheelEvent): { x: number; y: number } => {
    const r = overlay.getBoundingClientRect();

    return {
      x: ((e.clientX - r.left) * width) / Math.max(1, r.width),
      y: ((e.clientY - r.top) * height) / Math.max(1, r.height),
    };
  };

  const down = (e: PointerEvent): void => {
    if (e.button !== 0 || drag) {
      return;
    }

    grab(camera);
    camera.drag = true;
    hover = null;
    drag = { x: e.clientX, y: e.clientY, distance: 0, pointer: e.pointerId };
    overlay.style.cursor = "grabbing";
    overlay.setPointerCapture?.(e.pointerId);
    invalidate();
  };

  const move = (e: PointerEvent): void => {
    pointer = point(e);
    if (!drag) {
      pendingHover = true;
      invalidate();
      return;
    }
    if (drag.pointer !== e.pointerId) {
      return;
    }

    const dx = e.clientX - drag.x;
    const dy = e.clientY - drag.y;

    drag.x = e.clientX;
    drag.y = e.clientY;
    drag.distance += Math.abs(dx) + Math.abs(dy);
    orbit(camera, dx, dy);
    invalidate();
  };

  const up = (e: PointerEvent): void => {
    const start = drag;

    if (!start || start.pointer !== e.pointerId) {
      return;
    }

    camera.drag = false;
    drag = null;

    if (overlay.hasPointerCapture?.(e.pointerId)) {
      overlay.releasePointerCapture(e.pointerId);
    }

    overlay.style.cursor = "grab";

    if (start.distance <= 4 && scene) {
      const p = point(e);

      selected = pick(scene, basis(), p.x, p.y);
      opts.onSelect?.(selected);
    }

    pendingHover = true;
    invalidate();
  };

  const cancel = (): void => {
    camera.drag = false;
    drag = null;
    hover = null;
    overlay.style.cursor = "grab";
    invalidate();
  };

  const leave = (): void => {
    pointer = null;
    pendingHover = true;

    if (!drag) {
      hover = null;
      invalidate();
    }
  };

  const wheel = (e: WheelEvent): void => {
    e.preventDefault();
    grab(camera);

    const p = point(e);
    const view = basis();
    const hit = scene ? pick(scene, view, p.x, p.y) : null;
    let depth = PD;

    if (scene && hit?.kind === "node") {
      const i = scene.idx.get(hit.id);

      if (i !== undefined) {
        const x = scene.x[i];
        const y = scene.y[i];
        const z = scene.z[i];

        if (x !== undefined && y !== undefined && z !== undefined) {
          depth = project(view, x, y, z).d;
        }
      }
    } else if (scene && hit?.kind === "cluster") {
      const cluster = scene.clusters[hit.id];

      if (cluster) {
        depth = project(view, cluster.x, cluster.y, 0).d;
      }
    }

    zoomAt(camera, p.x, p.y, width, height, wheelFactor(e.deltaY, e.deltaMode, height), depth);
    hover = null;
    pendingHover = true;
    pointer = p;
    invalidate();
  };

  const visibility = (): void => {
    if (!document.hidden) {
      camera.last = 0;
      invalidate();
      scheduleExpiry();
    }
  };

  const colorChange = (): void => {
    theme = systemTheme();
    geo = null;
    invalidate();
  };

  const motionChange = (): void => {
    reducedMotion = motion.matches;

    if (reducedMotion) {
      grab(camera);
      camera.sv = 0;
    }

    invalidate();
  };

  overlay.style.cursor = "grab";
  overlay.addEventListener("pointerdown", down);
  overlay.addEventListener("pointermove", move);
  overlay.addEventListener("pointerup", up);
  overlay.addEventListener("pointercancel", cancel);
  overlay.addEventListener("lostpointercapture", cancel);
  overlay.addEventListener("pointerleave", leave);
  overlay.addEventListener("wheel", wheel, { passive: false });
  document.addEventListener("visibilitychange", visibility);
  colors.addEventListener("change", colorChange);
  window.addEventListener("memory-theme", colorChange);
  motion.addEventListener("change", motionChange);
  gpuCanvas.hidden = true;

  void createGpuRenderer(gpuCanvas).then((next) => {
    if (dead) {
      next?.destroy();
    } else {
      renderer = next;
      gpuCanvas.hidden = next === null;
      invalidate();
    }
  });

  invalidate();

  return {
    load(payload: GraphPayload): void {
      const oldClusterName = selected?.kind === "cluster" ? scene?.clusters[selected.id]?.name : undefined;

      scene = buildScene(payload);

      if (selected?.kind === "node" && !scene.idx.has(selected.id)) {
        selected = null;
      }
      if (selected?.kind === "cluster") {
        const c = scene.clusters.find((cluster) => cluster.name === oldClusterName);

        selected = c ? { kind: "cluster", id: c.id } : null;
      }

      hover = null;

      if (!fitted && (scene.n > 0 || scene.clusters.length > 0) && width > 0 && height > 0) {
        fitCamera(camera, frame());
        fitted = true;
      }

      geo = null;
      invalidate();
    },

    home(): void {
      grab(camera);
      home(camera, frame(), reducedMotion ? 0 : 900, performance.now());
      invalidate();
    },

    setAutoRotate(on: boolean): void {
      rotate = on;
      invalidate();
    },

    setLabelsVisible(visible: boolean): void {
      if (labelsVisible !== visible) {
        labelsVisible = visible;
        invalidate();
      }
    },

    select(target: Target | null): void {
      selected = target;
      invalidate();
    },

    setTrails(next: readonly Trail[]): void {
      trails = next;
      scheduleExpiry();
      invalidate();
    },

    setMatches(ids: readonly string[]): void {
      matches = ids;
      invalidate();
    },

    focus(ids: readonly string[], ms: number = 900): void {
      if (!scene || ids.length === 0) {
        return;
      }

      const points: { x: number; y: number; z: number }[] = [];
      let x0 = Infinity;
      let y0 = Infinity;
      let z0 = Infinity;
      let x1 = -Infinity;
      let y1 = -Infinity;
      let z1 = -Infinity;

      for (const id of ids) {
        const i = scene.idx.get(id);
        const c = scene.entities.get(id);
        const cluster = c === undefined ? undefined : scene.clusters[c];
        const nx = i === undefined ? undefined : scene.x[i];
        const ny = i === undefined ? undefined : scene.y[i];
        const nz = i === undefined ? undefined : scene.z[i];
        const p =
          nx !== undefined && ny !== undefined && nz !== undefined
            ? { x: nx, y: ny, z: nz }
            : cluster
              ? { x: cluster.x, y: cluster.y, z: 0 }
              : undefined;

        if (!p) {
          continue;
        }

        points.push(p);
        x0 = Math.min(x0, p.x);
        x1 = Math.max(x1, p.x);
        y0 = Math.min(y0, p.y);
        y1 = Math.max(y1, p.y);
        z0 = Math.min(z0, p.z);
        z1 = Math.max(z1, p.z);
      }

      if (points.length === 0) {
        return;
      }

      const x = (x0 + x1) / 2;
      const y = (y0 + y1) / 2;
      const z = (z0 + z1) / 2;
      const view = basisOf({ ...camera.cam, x, y, z, k: 1 }, width, height, scene.ext);
      let rx = 40;
      let ry = 40;

      for (const p of points) {
        const q = project(view, p.x, p.y, p.z);

        rx = Math.max(rx, Math.abs(q.x - width / 2));
        ry = Math.max(ry, Math.abs(q.y - height / 2));
      }

      const k = clampK(Math.min(2.2, (width * 0.32) / (rx + 24), (height * 0.36) / (ry + 24)));

      grab(camera);
      flyTo(camera, x, y, k, reducedMotion ? 0 : ms, performance.now(), z);
      invalidate();
    },

    resize(w: number, h: number): void {
      width = Math.max(0, w);
      height = Math.max(0, h);
      dpr = Math.min(2, window.devicePixelRatio || 1);

      for (const c of [gpuCanvas, overlay]) {
        c.width = Math.round(width * dpr);
        c.height = Math.round(height * dpr);
      }

      if (!fitted && scene && (scene.n > 0 || scene.clusters.length > 0) && width > 0 && height > 0) {
        fitCamera(camera, frame());
        fitted = true;
      }

      invalidate();
    },

    destroy(): void {
      dead = true;
      cancelAnimationFrame(raf);
      clearTimeout(expiryTimer);
      overlay.removeEventListener("pointerdown", down);
      overlay.removeEventListener("pointermove", move);
      overlay.removeEventListener("pointerup", up);
      overlay.removeEventListener("pointercancel", cancel);
      overlay.removeEventListener("lostpointercapture", cancel);
      overlay.removeEventListener("pointerleave", leave);
      overlay.removeEventListener("wheel", wheel);
      document.removeEventListener("visibilitychange", visibility);
      colors.removeEventListener("change", colorChange);
      window.removeEventListener("memory-theme", colorChange);
      motion.removeEventListener("change", motionChange);
      renderer?.destroy();
      renderer = null;
    },
  };
};
