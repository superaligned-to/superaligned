import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { join, resolve } from "node:path";
import test from "node:test";

const windowsDir = resolve(import.meta.dirname, "..", "packaging", "windows");
const PNG_SIGNATURE = Buffer.from([0x89, 0x50, 0x4e, 0x47, 0x0d, 0x0a, 0x1a, 0x0a]);
const OFFICIAL_BLACK_RGB = [0x0c, 0x0f, 0x17];

function parseBmp24(buf) {
  assert.ok(buf.length >= 54, "BMP buffer must be at least 54 bytes");
  const signature = buf.subarray(0, 2).toString("ascii");
  const fileSize = buf.readUInt32LE(2);
  const reserved = buf.readUInt32LE(6);
  const pixelOffset = buf.readUInt32LE(10);
  const dibHeaderSize = buf.readUInt32LE(14);
  const width = buf.readInt32LE(18);
  const height = buf.readInt32LE(22);
  const planes = buf.readUInt16LE(26);
  const bitsPerPixel = buf.readUInt16LE(28);
  const compression = buf.readUInt32LE(30);
  const imageSize = buf.readUInt32LE(34);
  return {
    signature,
    fileSize,
    reserved,
    pixelOffset,
    dibHeaderSize,
    width,
    height,
    planes,
    bitsPerPixel,
    compression,
    imageSize,
  };
}

function readBmpPixelRgb(buf, header, x, y) {
  const stride = Math.ceil((header.width * 3) / 4) * 4;
  const row = header.height - 1 - y;
  const offset = header.pixelOffset + row * stride + x * 3;
  return [buf[offset + 2], buf[offset + 1], buf[offset]];
}

function parseIcoDirectory(buf) {
  assert.ok(buf.length >= 6, "ICO buffer must be at least 6 bytes");
  const reserved = buf.readUInt16LE(0);
  const type = buf.readUInt16LE(2);
  const count = buf.readUInt16LE(4);
  assert.ok(buf.length >= 6 + count * 16, "ICO directory table truncated");
  const entries = [];
  for (let i = 0; i < count; i += 1) {
    const base = 6 + i * 16;
    const rawWidth = buf.readUInt8(base);
    const rawHeight = buf.readUInt8(base + 1);
    const bitsPerPixel = buf.readUInt16LE(base + 6);
    const bytesInRes = buf.readUInt32LE(base + 8);
    const imageOffset = buf.readUInt32LE(base + 12);
    entries.push({
      width: rawWidth === 0 ? 256 : rawWidth,
      height: rawHeight === 0 ? 256 : rawHeight,
      bitsPerPixel,
      bytesInRes,
      imageOffset,
    });
  }
  return { reserved, type, count, entries };
}

for (const [filename, expectedWidth, expectedHeight] of [
  ["installer-header.bmp", 150, 57],
  ["installer-sidebar.bmp", 164, 314],
]) {
  test(`${filename} has a valid 24-bit BI_RGB BITMAPINFOHEADER and Superaligned artwork`, () => {
    const buf = readFileSync(join(windowsDir, filename));
    const header = parseBmp24(buf);
    const stride = Math.ceil((expectedWidth * 3) / 4) * 4;
    const expectedImageSize = stride * expectedHeight;

    assert.equal(header.signature, "BM");
    assert.equal(header.fileSize, buf.length);
    assert.equal(header.reserved, 0);
    assert.equal(header.pixelOffset, 54);
    assert.equal(header.dibHeaderSize, 40);
    assert.equal(header.width, expectedWidth);
    assert.equal(header.height, expectedHeight);
    assert.equal(header.planes, 1);
    assert.equal(header.bitsPerPixel, 24);
    assert.equal(header.compression, 0);
    assert.equal(header.imageSize, expectedImageSize);
    assert.equal(header.pixelOffset + expectedImageSize, buf.length);

    for (const [cx, cy] of [
      [0, 0],
      [expectedWidth - 1, 0],
      [0, expectedHeight - 1],
      [expectedWidth - 1, expectedHeight - 1],
    ]) {
      assert.deepEqual(readBmpPixelRgb(buf, header, cx, cy), OFFICIAL_BLACK_RGB);
    }

    let brightPixels = 0;
    for (let y = 0; y < expectedHeight; y += 1) {
      for (let x = 0; x < expectedWidth; x += 1) {
        const [r, g, b] = readBmpPixelRgb(buf, header, x, y);
        if (r >= 240 && g >= 240 && b >= 240) brightPixels += 1;
      }
    }
    assert.ok(brightPixels > 50, `${filename} should contain the white Superaligned wave mark`);
  });
}

test("icon.ico has valid ICO directory entries with multi-resolution PNG payloads", () => {
  const buf = readFileSync(join(windowsDir, "icon.ico"));
  const ico = parseIcoDirectory(buf);

  assert.equal(ico.reserved, 0);
  assert.equal(ico.type, 1);
  assert.ok(ico.count >= 4);

  const sizes = new Set();
  for (const entry of ico.entries) {
    assert.equal(entry.width, entry.height);
    assert.equal(entry.bitsPerPixel, 32);
    assert.ok(entry.bytesInRes > 8);
    assert.ok(entry.imageOffset + entry.bytesInRes <= buf.length);
    const payload = buf.subarray(entry.imageOffset, entry.imageOffset + entry.bytesInRes);
    assert.deepEqual(payload.subarray(0, 8), PNG_SIGNATURE);
    sizes.add(entry.width);
  }

  for (const required of [16, 32, 48, 256]) {
    assert.ok(sizes.has(required), `icon.ico missing ${required}x${required} entry`);
  }
});
