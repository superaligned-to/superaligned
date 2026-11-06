/**
 * The flat field drawn by the GPU.
 *
 * Canvas 2D repaints every disc and every line on the CPU each frame, which is
 * why a corpus of twenty thousand memories is a slideshow. WebGPU takes the
 * same field as instances: one quad per node, one quad per line, and the
 * fragment shaders do the anti-aliasing, the hollow entities and the halos.
 * The camera, the drift and the depth mix are uniforms, so panning, zooming and
 * breathing cost no upload at all.
 *
 * Text stays on a canvas above this one. A glyph atlas is a real project and a
 * browser already has the font; the two surfaces are composited by the
 * compositor, not by either renderer.
 */

/**
 * x, y, z, radius | phase, flags, pad, pad | r, g, b, a
 *
 * Every stride is a whole number of vec4s: a vertex attribute may not reach
 * past the stride of the buffer it reads.
 */
export const GPU_NODE_FLOATS = 12;
/** ax, ay, az, width | bx, by, bz, dash | r, g, b, a | phaseA, phaseB, pad, pad */
export const GPU_LINE_FLOATS = 16;
/** size, dpr, mode, zMix, time, amplitude, light | view | basis (5 × vec4) */
const UNIFORM_FLOATS = 8 + 4 + 20;

export interface GpuGeometry {
  /** Changes when the instance data must be uploaded again. */
  readonly key: string;
  readonly nodes: Float32Array;
  readonly nodeCount: number;
  readonly lines: Float32Array;
  readonly lineCount: number;
}

export interface GpuCamera {
  readonly mode: "2d" | "3d";
  readonly zMix: number;
  readonly light: boolean;
  readonly time: number;
  readonly amplitude: number;
  /** px, py, pz, dist | rx, ry, rz, near | ux, uy, uz, span | fx, fy, fz, k | cx, cy */
  readonly basis: Float32Array;
}

export interface GpuRenderer {
  /** Uploads geometry when its key changed, then draws one frame. */
  draw(frame: { geometry: GpuGeometry; camera: GpuCamera }, width: number, height: number): void;
  readonly backend: string;
  destroy(): void;
}

const NODE_WGSL = /* wgsl */ `
struct U {
  size: vec2f,
  dpr: f32,
  mode: f32,
  zMix: f32,
  time: f32,
  amp: f32,
  light: f32,
  view: vec4f,
  bP: vec4f,
  bR: vec4f,
  bU: vec4f,
  bF: vec4f,
  bC: vec4f,
};
@group(0) @binding(0) var<uniform> u: U;

// Mirrors floatOffset() in float.ts: same two periods, same 0.78 on y.
fn drift(phase: f32) -> vec2f {
  return vec2f(sin(u.time * 0.00025 + phase), cos(u.time * 0.0002 + phase * 1.7) * 0.78) * u.amp;
}

// Mirrors project() in graph-3d.ts: returns screen x, y, scale, depth mix.
fn project(p: vec3f) -> vec4f {
  let rel = p - u.bP.xyz;
  let d = dot(rel, u.bF.xyz);
  let s = (u.bP.w * u.bF.w) / max(d, u.bP.w * 0.05);
  let uu = clamp((d - u.bR.w) / max(0.0001, u.bU.w), 0.0, 1.0);
  return vec4f(u.bC.x + dot(rel, u.bR.xyz) * s, u.bC.y + dot(rel, u.bU.xyz) * s, s, uu);
}

fn to_ndc(px: vec2f) -> vec4f {
  return vec4f(px.x / u.size.x * 2.0 - 1.0, 1.0 - px.y / u.size.y * 2.0, 0.0, 1.0);
}

struct NodeOut {
  @builtin(position) pos: vec4f,
  @location(0) local: vec2f,
  @location(1) color: vec4f,
  @location(2) flags: f32,
  @location(3) radius: f32,
  @location(4) depth: f32,
};

@vertex
fn node_vs(
  @builtin(vertex_index) vi: u32,
  @location(0) a: vec4f,
  @location(1) b: vec4f,
  @location(2) c: vec4f,
) -> NodeOut {
  var corners = array<vec2f, 6>(
    vec2f(-1.0, -1.0), vec2f(1.0, -1.0), vec2f(-1.0, 1.0),
    vec2f(-1.0, 1.0), vec2f(1.0, -1.0), vec2f(1.0, 1.0),
  );
  let corner = corners[vi];
  let p = project(vec3f(a.x, a.y, a.z * u.zMix));
  let radius = max(0.6, a.w * p.z);
  // One and a half pixels of slack: the rim's own anti-aliasing lives there.
  let reach = radius + 1.5;
  let center = p.xy + drift(b.x);
  var out: NodeOut;
  // Off the frame is off the frame: the quad collapses to a degenerate point
  // and the rasterizer drops it before it can cost a fragment.
  let away = center.x + reach < 0.0 || center.x - reach > u.size.x
    || center.y + reach < 0.0 || center.y - reach > u.size.y;
  out.pos = select(to_ndc(center + corner * reach), vec4f(2.0, 2.0, 0.0, 1.0), away);
  out.local = corner;
  out.color = c;
  out.flags = b.y;
  out.radius = radius;
  out.depth = select(1.0, p.w, u.mode > 0.5);
  return out;
}

/**
 * Coverage of a disc, in pixels rather than in derivatives: a dot smaller than
 * a pixel still gets its own soft edge instead of swallowing the quad it is
 * drawn in.
 */
fn disc(dist: f32, radius: f32) -> f32 {
  let aa = 0.75;
  return clamp((radius - dist) / aa + 0.5, 0.0, 1.0);
}

@fragment
fn node_fs(in: NodeOut) -> @location(0) vec4f {
  let dist = length(in.local) * (in.radius + 1.5);
  // The coverage is the shape: without it the quad itself is what gets drawn,
  // and a field of discs reads as a field of squares.
  let solid = disc(dist, in.radius);
  let hollow = in.flags > 0.5;
  var alpha = in.color.a * solid;
  if (hollow) {
    // A ring at the rim, so an entity reads as a join rather than a claim.
    let inner = disc(dist, max(0.6, in.radius - 1.8));
    alpha = max(alpha * 0.2, (solid - inner) * in.color.a);
  }
  // Far dots recede rather than disappear: the volume needs its depth cue.
  alpha = alpha * (1.0 - in.depth * 0.45);
  return vec4f(in.color.rgb * alpha, alpha);
}
`;

const LINE_WGSL = /* wgsl */ `
struct U {
  size: vec2f,
  dpr: f32,
  mode: f32,
  zMix: f32,
  time: f32,
  amp: f32,
  light: f32,
  view: vec4f,
  bP: vec4f,
  bR: vec4f,
  bU: vec4f,
  bF: vec4f,
  bC: vec4f,
};
@group(0) @binding(0) var<uniform> u: U;

fn drift(phase: f32) -> vec2f {
  return vec2f(sin(u.time * 0.00025 + phase), cos(u.time * 0.0002 + phase * 1.7) * 0.78) * u.amp;
}

fn project(p: vec3f) -> vec4f {
  let rel = p - u.bP.xyz;
  let d = dot(rel, u.bF.xyz);
  let s = (u.bP.w * u.bF.w) / max(d, u.bP.w * 0.05);
  let uu = clamp((d - u.bR.w) / max(0.0001, u.bU.w), 0.0, 1.0);
  return vec4f(u.bC.x + dot(rel, u.bR.xyz) * s, u.bC.y + dot(rel, u.bU.xyz) * s, s, uu);
}

fn to_ndc(px: vec2f) -> vec4f {
  return vec4f(px.x / u.size.x * 2.0 - 1.0, 1.0 - px.y / u.size.y * 2.0, 0.0, 1.0);
}

struct LineOut {
  @builtin(position) pos: vec4f,
  @location(0) across: f32,
  @location(1) along: f32,
  @location(2) half: f32,
  @location(3) color: vec4f,
  @location(4) dash: f32,
  @location(5) depth: f32,
};

@vertex
fn line_vs(
  @builtin(vertex_index) vi: u32,
  @location(0) a: vec4f,
  @location(1) b: vec4f,
  @location(2) c: vec4f,
  @location(3) ph: vec4f,
) -> LineOut {
  var corners = array<vec2f, 6>(
    vec2f(0.0, -1.0), vec2f(1.0, -1.0), vec2f(0.0, 1.0),
    vec2f(0.0, 1.0), vec2f(1.0, -1.0), vec2f(1.0, 1.0),
  );
  let corner = corners[vi];
  let pa = project(vec3f(a.x, a.y, a.z * u.zMix));
  let pb = project(vec3f(b.x, b.y, b.z * u.zMix));
  let sa = pa.xy + drift(ph.x);
  let sb = pb.xy + drift(ph.y);
  let dir = sb - sa;
  let len = max(0.001, length(dir));
  let nrm = vec2f(-dir.y, dir.x) / len;
  let half = max(0.35, a.w * 0.5) + 0.5;
  let p = mix(sa, sb, corner.x) + nrm * corner.y * half;
  // A segment with both ends past the same edge cannot cross the frame, so it
  // is collapsed; one end inside keeps the whole line.
  let margin = half + 2.0;
  let away = (sa.x < -margin && sb.x < -margin)
    || (sa.x > u.size.x + margin && sb.x > u.size.x + margin)
    || (sa.y < -margin && sb.y < -margin)
    || (sa.y > u.size.y + margin && sb.y > u.size.y + margin);
  var out: LineOut;
  out.pos = select(to_ndc(p), vec4f(2.0, 2.0, 0.0, 1.0), away);
  out.across = corner.y;
  out.along = corner.x * len;
  out.half = half;
  out.color = c;
  out.dash = b.w;
  out.depth = select(1.0, (pa.w + pb.w) * 0.5, u.mode > 0.5);
  return out;
}

@fragment
fn line_fs(in: LineOut) -> @location(0) vec4f {
  let dist = abs(in.across) * in.half;
  let aa = 0.6;
  var alpha = in.color.a * clamp((in.half - dist) / aa + 0.5, 0.0, 1.0);
  if (in.dash > 0.0) {
    // Half on, half off, in world-independent pixels: a co-occurrence chain
    // reads as a chain at every zoom.
    alpha = alpha * step(fract(in.along / in.dash), 0.5);
  }
  alpha = alpha * (1.0 - in.depth * 0.45);
  return vec4f(in.color.rgb * alpha, alpha);
}
`;

interface Buffers {
  node: GPUBuffer | null;
  line: GPUBuffer | null;
}

function makePipeline(
  device: GPUDevice,
  format: GPUTextureFormat,
  code: string,
  stages: { vertex: string; fragment: string },
  buffers: GPUVertexBufferLayout[],
): GPURenderPipeline {
  const module = device.createShaderModule({ code });
  return device.createRenderPipeline({
    layout: "auto",
    vertex: { module, entryPoint: stages.vertex, buffers },
    fragment: { module, entryPoint: stages.fragment, targets: [{ format, blend: ALPHA_BLEND }] },
    primitive: { topology: "triangle-list" },
  });
}

const ALPHA_BLEND: GPUBlendState = {
  color: { srcFactor: "one", dstFactor: "one-minus-src-alpha", operation: "add" },
  alpha: { srcFactor: "one", dstFactor: "one-minus-src-alpha", operation: "add" },
};

const attrs = (...spec: [number, GPUVertexFormat, number][]): GPUVertexAttribute[] =>
  spec.map(([shaderLocation, format, offset]) => ({ shaderLocation, format, offset }));

/**
 * One buffer, stepped once per instance. Without `stepMode: "instance"` the
 * attributes advance per vertex instead, every instance reads the first few
 * slots of the buffer, and the field renders as a single garbage quad.
 */
const instanceBuffer = (
  arrayStride: number,
  attributes: GPUVertexAttribute[],
): GPUVertexBufferLayout => ({ arrayStride, stepMode: "instance", attributes });

/**
 * Builds the renderer, or nothing when this browser has no WebGPU. A caller
 * that gets nothing keeps the canvas path, so the fallback is the same code
 * that ran before rather than a second-class mode.
 */
const debugGpu = typeof location !== "undefined" && new URLSearchParams(location.search).has("debug-gpu");

export async function createGpuRenderer(canvas: HTMLCanvasElement): Promise<GpuRenderer | null> {
  if (typeof navigator === "undefined" || navigator.gpu === undefined) return null;
  let device: GPUDevice;
  try {
    const adapter = await navigator.gpu.requestAdapter({ powerPreference: "high-performance" });
    if (adapter === null) return null;
    device = await adapter.requestDevice();
  } catch {
    return null;
  }

  const context = canvas.getContext("webgpu");
  if (context === null) {
    device.destroy();
    return null;
  }
  const format = navigator.gpu.getPreferredCanvasFormat();
  context.configure({ device, format, alphaMode: "premultiplied" });

  const nodePipeline = makePipeline(device, format, NODE_WGSL, { vertex: "node_vs", fragment: "node_fs" }, [
    instanceBuffer(GPU_NODE_FLOATS * 4, attrs([0, "float32x4", 0], [1, "float32x4", 16], [2, "float32x4", 32])),
  ]);
  const linePipeline = makePipeline(device, format, LINE_WGSL, { vertex: "line_vs", fragment: "line_fs" }, [
    instanceBuffer(GPU_LINE_FLOATS * 4, attrs([0, "float32x4", 0], [1, "float32x4", 16], [2, "float32x4", 32], [3, "float32x4", 48])),
  ]);
  const uniform = device.createBuffer({
    size: UNIFORM_FLOATS * 4,
    usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
  });
  const uniforms = new Float32Array(UNIFORM_FLOATS);
  const nodeBind = device.createBindGroup({ layout: nodePipeline.getBindGroupLayout(0), entries: [{ binding: 0, resource: { buffer: uniform } }] });
  const lineBind = device.createBindGroup({ layout: linePipeline.getBindGroupLayout(0), entries: [{ binding: 0, resource: { buffer: uniform } }] });

  const buffers: Buffers = { node: null, line: null };
  let uploadedKey: string | null = null;
  let uploadedCounts = { node: 0, line: 0 };

  const upload = (name: keyof Buffers, data: Float32Array, usage: number): GPUBuffer | null => {
    if (data.length === 0) {
      buffers[name]?.destroy();
      buffers[name] = null;
      return null;
    }
    const size = Math.ceil(data.byteLength / 4) * 4;
    if (buffers[name] === null || buffers[name]!.size < size) {
      buffers[name]?.destroy();
      buffers[name] = device.createBuffer({ size, usage: usage | GPUBufferUsage.COPY_DST });
    }
    device.queue.writeBuffer(buffers[name]!, 0, data.buffer as ArrayBuffer, data.byteOffset, data.byteLength);
    return buffers[name];
  };

  return {
    backend: "webgpu",
    draw(frame, width, height) {
      const { geometry, camera } = frame;
      if (geometry.key !== uploadedKey) {
        upload("node", geometry.nodes, GPUBufferUsage.VERTEX);
        upload("line", geometry.lines, GPUBufferUsage.VERTEX);
        uploadedKey = geometry.key;
        uploadedCounts = { node: geometry.nodeCount, line: geometry.lineCount };
      }
      uniforms[0] = width;
      uniforms[1] = height;
      uniforms[2] = canvas.width === 0 ? 1 : canvas.width / Math.max(1, width);
      uniforms[3] = camera.mode === "3d" ? 1 : 0;
      uniforms[4] = camera.zMix;
      uniforms[5] = camera.time;
      uniforms[6] = camera.amplitude;
      uniforms[7] = camera.light ? 1 : 0;
      uniforms[8] = 0;
      uniforms[9] = 0;
      uniforms[10] = 0;
      uniforms[11] = 0;
      uniforms.set(camera.basis, 12);
      device.queue.writeBuffer(uniform, 0, uniforms.buffer as ArrayBuffer, uniforms.byteOffset, uniforms.byteLength);

      if (debugGpu) {
        // eslint-disable-next-line no-console
        console.log("gpu-frame", JSON.stringify({
          key: geometry.key,
          counts: uploadedCounts,
          size: [uniforms[0], uniforms[1]],
          mode: uniforms[3],
          zMix: uniforms[4],
          amp: uniforms[6],
          basis: Array.from(camera.basis.slice(0, 20)).map((v) => +v.toFixed(3)),
          node0: Array.from(geometry.nodes.slice(0, 12)).map((v) => +v.toFixed(3)),
          line0: geometry.lineCount > 0 ? Array.from(geometry.lines.slice(0, 16)).map((v) => +v.toFixed(3)) : null,
        }));
      }

      const encoder = device.createCommandEncoder();
      const pass = encoder.beginRenderPass({
        colorAttachments: [{
          view: context.getCurrentTexture().createView(),
          clearValue: { r: 0, g: 0, b: 0, a: 0 },
          loadOp: "clear",
          storeOp: "store",
        }],
      });
      if (buffers.line !== null) {
        pass.setPipeline(linePipeline);
        pass.setBindGroup(0, lineBind);
        pass.setVertexBuffer(0, buffers.line);
        pass.draw(6, uploadedCounts.line);
      }
      if (buffers.node !== null) {
        pass.setPipeline(nodePipeline);
        pass.setBindGroup(0, nodeBind);
        pass.setVertexBuffer(0, buffers.node);
        pass.draw(6, uploadedCounts.node);
      }
      pass.end();
      device.queue.submit([encoder.finish()]);
    },
    destroy() {
      buffers.node?.destroy();
      buffers.line?.destroy();
      uniform.destroy();
      device.destroy();
    },
  };
}
