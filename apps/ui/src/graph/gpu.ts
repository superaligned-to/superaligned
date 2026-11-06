import { Data, Effect } from "effect";

/**
 * Instance strides must match scene uploads and contain whole vec4 attributes.
 * Node: x, y, z, radius | pad, flags, pad, pad | r, g, b, a.
 */
export const GPU_NODE_FLOATS = 12;

/** Line: ax, ay, az, width | bx, by, bz, dash | r, g, b, a | padding vec4. */
export const GPU_LINE_FLOATS = 16;

/** A vec2 size, two alignment floats, then five vec4 camera basis rows. */
const UNIFORM_FLOATS = 4 + 20;

export interface GpuGeometry {
  /** Changes when the instance data must be uploaded again. */
  readonly key: string;
  readonly nodes: Float32Array;
  readonly nodeCount: number;
  readonly lines: Float32Array;
  readonly lineCount: number;
}

export interface GpuCamera {
  /** px, py, pz, dist | rx, ry, rz, near | ux, uy, uz, span | fx, fy, fz, k | cx, cy */
  readonly basis: Float32Array;
}

export interface GpuRenderer {
  /** Uploads geometry when its key changed, then draws one frame. */
  draw(frame: { geometry: GpuGeometry; camera: GpuCamera }, width: number, height: number): void;
  destroy(): void;
}

const NODE_WGSL = /* wgsl */ `
struct U {
  size: vec2f,
  bP: vec4f,
  bR: vec4f,
  bU: vec4f,
  bF: vec4f,
  bC: vec4f,
};
@group(0) @binding(0) var<uniform> u: U;

// Keep projection consistent with the CPU label and picking paths.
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
  let p = project(a.xyz);
  let radius = max(0.6, a.w * p.z);
  // Anti-aliasing extends beyond the disc's nominal radius.
  let reach = radius + 1.5;
  let center = p.xy;
  var out: NodeOut;
  let away = center.x + reach < 0.0 || center.x - reach > u.size.x
    || center.y + reach < 0.0 || center.y - reach > u.size.y;
  out.pos = select(to_ndc(center + corner * reach), vec4f(2.0, 2.0, 0.0, 1.0), away);
  out.local = corner;
  out.color = c;
  out.flags = b.y;
  out.radius = radius;
  out.depth = p.w;
  return out;
}

fn disc(dist: f32, radius: f32) -> f32 {
  let aa = 0.75;
  return clamp((radius - dist) / aa + 0.5, 0.0, 1.0);
}

@fragment
fn node_fs(in: NodeOut) -> @location(0) vec4f {
  let dist = length(in.local) * (in.radius + 1.5);
  let solid = disc(dist, in.radius);
  let hollow = in.flags > 0.5;
  var alpha = in.color.a * solid;
  if (hollow) {
    let inner = disc(dist, max(0.6, in.radius - 1.8));
    alpha = max(alpha * 0.2, (solid - inner) * in.color.a);
  }
  alpha = alpha * (1.0 - in.depth * 0.45);
  return vec4f(in.color.rgb * alpha, alpha);
}
`;

const LINE_WGSL = /* wgsl */ `
struct U {
  size: vec2f,
  bP: vec4f,
  bR: vec4f,
  bU: vec4f,
  bF: vec4f,
  bC: vec4f,
};
@group(0) @binding(0) var<uniform> u: U;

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
  @location(3) padding: vec4f,
) -> LineOut {
  var corners = array<vec2f, 6>(
    vec2f(0.0, -1.0), vec2f(1.0, -1.0), vec2f(0.0, 1.0),
    vec2f(0.0, 1.0), vec2f(1.0, -1.0), vec2f(1.0, 1.0),
  );
  let corner = corners[vi];
  let pa = project(a.xyz);
  let pb = project(b.xyz);
  let sa = pa.xy;
  let sb = pb.xy;
  let dir = sb - sa;
  let len = max(0.001, length(dir));
  let nrm = vec2f(-dir.y, dir.x) / len;
  let half = max(0.35, a.w * 0.5) + 0.5;
  let p = mix(sa, sb, corner.x) + nrm * corner.y * half;
  // Endpoints beyond the same edge cannot cross the viewport.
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
  out.depth = (pa.w + pb.w) * 0.5;
  return out;
}

@fragment
fn line_fs(in: LineOut) -> @location(0) vec4f {
  let dist = abs(in.across) * in.half;
  let aa = 0.6;
  var alpha = in.color.a * clamp((in.half - dist) / aa + 0.5, 0.0, 1.0);
  if (in.dash > 0.0) {
    // Dash lengths stay in screen pixels at every zoom.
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

const instanceBuffer = (arrayStride: number, attributes: GPUVertexAttribute[]): GPUVertexBufferLayout => ({
  arrayStride,
  stepMode: "instance",
  attributes,
});

class GpuUnavailable extends Data.TaggedError("GpuUnavailable")<{
  readonly reason: string;
  readonly cause?: unknown;
}> {}

function bestEffort<A>(reason: string, fn: () => Effect.Effect<A, GpuUnavailable>): Effect.Effect<A | null> {
  return Effect.suspend(fn).pipe(
    Effect.catchTag("GpuUnavailable", (failure) =>
      Effect.sync(() => {
        console.warn(reason, failure);
        return null;
      }),
    ),
  );
}

function acquireGpuRenderer(canvas: HTMLCanvasElement): Effect.Effect<GpuRenderer, GpuUnavailable> {
  return Effect.gen(function* () {
    const gpu = typeof navigator === "undefined" ? undefined : navigator.gpu;
    if (gpu === undefined) {
      return yield* Effect.fail(new GpuUnavailable({ reason: "WebGPU is not available" }));
    }

    const adapter = yield* Effect.tryPromise({
      try: () => gpu.requestAdapter({ powerPreference: "high-performance" }),
      catch: (cause) => new GpuUnavailable({ reason: "WebGPU adapter request failed", cause }),
    });
    if (adapter === null) {
      return yield* Effect.fail(new GpuUnavailable({ reason: "No WebGPU adapter is available" }));
    }

    const device = yield* Effect.tryPromise({
      try: () => adapter.requestDevice(),
      catch: (cause) => new GpuUnavailable({ reason: "WebGPU device request failed", cause }),
    });

    return yield* Effect.gen(function* () {
      const context = yield* Effect.try({
        try: () => canvas.getContext("webgpu"),
        catch: (cause) => new GpuUnavailable({ reason: "WebGPU canvas context acquisition failed", cause }),
      });
      if (context === null) {
        return yield* Effect.fail(new GpuUnavailable({ reason: "WebGPU canvas context is not available" }));
      }

      const format = gpu.getPreferredCanvasFormat();
      yield* Effect.try({
        try: () => context.configure({ device, format, alphaMode: "premultiplied" }),
        catch: (cause) => new GpuUnavailable({ reason: "WebGPU canvas configuration failed", cause }),
      });

      return yield* Effect.sync(() => makeRenderer(device, context, format));
    }).pipe(Effect.onError(() => Effect.sync(() => device.destroy())));
  });
}

export function createGpuRenderer(canvas: HTMLCanvasElement): Promise<GpuRenderer | null> {
  return Effect.runPromise(
    bestEffort("WebGPU initialization unavailable; using the CPU renderer", () => acquireGpuRenderer(canvas)),
  );
}

function makeRenderer(device: GPUDevice, context: GPUCanvasContext, format: GPUTextureFormat): GpuRenderer {
  const nodePipeline = makePipeline(device, format, NODE_WGSL, { vertex: "node_vs", fragment: "node_fs" }, [
    instanceBuffer(GPU_NODE_FLOATS * 4, attrs([0, "float32x4", 0], [1, "float32x4", 16], [2, "float32x4", 32])),
  ]);
  const linePipeline = makePipeline(device, format, LINE_WGSL, { vertex: "line_vs", fragment: "line_fs" }, [
    instanceBuffer(
      GPU_LINE_FLOATS * 4,
      attrs([0, "float32x4", 0], [1, "float32x4", 16], [2, "float32x4", 32], [3, "float32x4", 48]),
    ),
  ]);
  const uniform = device.createBuffer({
    size: UNIFORM_FLOATS * 4,
    usage: GPUBufferUsage.UNIFORM | GPUBufferUsage.COPY_DST,
  });
  const uniforms = new Float32Array(UNIFORM_FLOATS);
  const nodeBind = device.createBindGroup({
    layout: nodePipeline.getBindGroupLayout(0),
    entries: [{ binding: 0, resource: { buffer: uniform } }],
  });
  const lineBind = device.createBindGroup({
    layout: linePipeline.getBindGroupLayout(0),
    entries: [{ binding: 0, resource: { buffer: uniform } }],
  });

  const buffers: Buffers = { node: null, line: null };
  let uploadedKey: string | null = null;
  let uploadedCounts = { node: 0, line: 0 };

  const upload = (name: keyof Buffers, data: Float32Array, usage: number): void => {
    if (data.length === 0) {
      buffers[name]?.destroy();
      buffers[name] = null;
      return;
    }

    const size = data.byteLength;
    let buffer = buffers[name];
    if (buffer === null || buffer.size < size) {
      buffer?.destroy();
      buffer = device.createBuffer({ size, usage: usage | GPUBufferUsage.COPY_DST });
      buffers[name] = buffer;
    }

    device.queue.writeBuffer(buffer, 0, data.buffer, data.byteOffset, data.byteLength);
  };

  return {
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
      uniforms.set(camera.basis, 4);
      device.queue.writeBuffer(uniform, 0, uniforms.buffer, uniforms.byteOffset, uniforms.byteLength);

      const encoder = device.createCommandEncoder();
      const pass = encoder.beginRenderPass({
        colorAttachments: [
          {
            view: context.getCurrentTexture().createView(),
            clearValue: { r: 0, g: 0, b: 0, a: 0 },
            loadOp: "clear",
            storeOp: "store",
          },
        ],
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
