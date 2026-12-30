import { mkdirSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { crc32, deflateSync } from "node:zlib";

const BLUE = [0x3d, 0x5a, 0xfe];
const VIOLET = [0x8a, 0x63, 0xe0];
const GRAY = [0xa6, 0xa6, 0xa6];
const AMBER = [0xe0, 0xa0, 0x20];
const TEAL = [0x0e, 0x9a, 0xa2];

const INKS = {
  B: [BLUE, 1],
  b: [BLUE, 0.55],
  1: [BLUE, 0.2],
  V: [VIOLET, 1],
  v: [VIOLET, 0.55],
  2: [VIOLET, 0.2],
  G: [GRAY, 1],
  g: [GRAY, 0.55],
  3: [GRAY, 0.2],
  A: [AMBER, 1],
  t: [TEAL, 0.55],
};

export const ART = {
  "windows/installer-sidebar.bmp": {
    width: 164,
    height: 314,
    size: 41,
    x: 0,
    y: 27,
    rows: ["2...", "b...", "Bv..", "3g2.", "vBb.", "AGV3", "BvgB"],
  },
  "windows/installer-header.bmp": {
    width: 150,
    height: 57,
    size: 19,
    x: 17,
    y: 0,
    rows: ["..3.gvB", ".1.2VBg", "2.vBGbV"],
  },
  "macos/resources/background.png": {
    width: 160,
    height: 200,
    size: 40,
    x: 0,
    y: 0,
    scale: 2,
    rows: ["2...", "b1..", "Bv..", "gAV3", ".bGv"],
  },
};

const draw = ({ width, height, size, x, y, rows, scale = 1 }) => {
  const w = width * scale;
  const h = height * scale;
  const rgba = Buffer.alloc(w * h * 4);
  rows.forEach((row, r) => {
    [...row].forEach((key, c) => {
      if (key === ".") return;
      const [rgb, opacity] = INKS[key];
      const left = x + c * size;
      const top = y + r * size;
      if (left + size > width || top + size > height) throw new Error(`square ${c},${r} is cut`);
      for (let py = top * scale; py < (top + size) * scale; py += 1) {
        for (let px = left * scale; px < (left + size) * scale; px += 1) {
          rgba.set([...rgb, Math.round(opacity * 255)], (py * w + px) * 4);
        }
      }
    });
  });
  return { width: w, height: h, scale, rgba };
};

const encodeBmp = ({ width, height, rgba }) => {
  const stride = Math.ceil((width * 3) / 4) * 4;
  const buf = Buffer.alloc(54 + stride * height);
  buf.write("BM", 0, "ascii");
  buf.writeUInt32LE(buf.length, 2);
  buf.writeUInt32LE(54, 10);
  buf.writeUInt32LE(40, 14);
  buf.writeInt32LE(width, 18);
  buf.writeInt32LE(height, 22);
  buf.writeUInt16LE(1, 26);
  buf.writeUInt16LE(24, 28);
  buf.writeUInt32LE(stride * height, 34);
  buf.writeInt32LE(2835, 38);
  buf.writeInt32LE(2835, 42);
  for (let y = 0; y < height; y += 1) {
    for (let x = 0; x < width; x += 1) {
      const src = (y * width + x) * 4;
      const dst = 54 + (height - 1 - y) * stride + x * 3;
      const alpha = rgba[src + 3] / 255;
      for (const i of [0, 1, 2]) {
        buf[dst + i] = Math.round(255 + (rgba[src + 2 - i] - 255) * alpha);
      }
    }
  }
  return buf;
};

const chunk = (type, data) => {
  const body = Buffer.concat([Buffer.from(type, "ascii"), data]);
  const buf = Buffer.alloc(body.length + 8);
  buf.writeUInt32BE(data.length, 0);
  body.copy(buf, 4);
  buf.writeUInt32BE(crc32(body), body.length + 4);
  return buf;
};

const encodePng = ({ width, height, scale, rgba }) => {
  const raw = Buffer.alloc((width * 4 + 1) * height);
  for (let y = 0; y < height; y += 1) {
    rgba.copy(raw, y * (width * 4 + 1) + 1, y * width * 4, (y + 1) * width * 4);
  }
  const head = Buffer.from([0, 0, 0, 0, 0, 0, 0, 0, 8, 6, 0, 0, 0]);
  head.writeUInt32BE(width, 0);
  head.writeUInt32BE(height, 4);
  const density = Buffer.alloc(9);
  density.writeUInt32BE(2835 * scale, 0);
  density.writeUInt32BE(2835 * scale, 4);
  density[8] = 1;
  return Buffer.concat([
    Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]),
    chunk("IHDR", head),
    chunk("pHYs", density),
    chunk("IDAT", deflateSync(raw, { level: 9 })),
    chunk("IEND", Buffer.alloc(0)),
  ]);
};

export const encode = (name) => (name.endsWith(".bmp") ? encodeBmp : encodePng)(draw(ART[name]));

if (import.meta.main) {
  for (const name of Object.keys(ART)) {
    const out = join(import.meta.dirname, name);
    mkdirSync(dirname(out), { recursive: true });
    writeFileSync(out, encode(name));
  }
}
