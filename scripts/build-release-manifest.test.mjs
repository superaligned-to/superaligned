import assert from "node:assert/strict";
import { mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import test from "node:test";
import { buildReleaseManifest, formatForFilename, RELEASE_TARGETS } from "./build-release-manifest.mjs";

const sha = (ch) => ch.repeat(64);

function populateValidDir(dir) {
  const filesByTarget = {
    "darwin-arm64": [
      ["superaligned-darwin-arm64.tar.gz", sha("1")],
      ["superaligned-darwin-arm64.pkg", sha("2")],
    ],
    "darwin-x86_64": [
      ["superaligned-darwin-x86_64.tar.gz", sha("3")],
      ["superaligned-darwin-x86_64.pkg", sha("4")],
    ],
    "linux-x86_64": [
      ["superaligned-linux-x86_64.tar.gz", sha("5")],
      ["superaligned-linux-x86_64.deb", sha("6")],
      ["superaligned-linux-x86_64.rpm", sha("7")],
    ],
    "linux-aarch64": [
      ["superaligned-linux-aarch64.tar.gz", sha("8")],
      ["superaligned-linux-aarch64.deb", sha("9")],
      ["superaligned-linux-aarch64.rpm", sha("a")],
    ],
    "windows-x86_64": [
      ["superaligned-windows-x86_64.tar.gz", sha("b")],
      ["superaligned-windows-x86_64.zip", sha("c")],
      ["superaligned-windows-x86_64-setup.exe", sha("d")],
      ["superaligned-windows-x86_64.msi", sha("e")],
    ],
    "windows-aarch64": [
      ["superaligned-windows-aarch64.tar.gz", sha("f")],
      ["superaligned-windows-aarch64.zip", sha("0")],
      ["superaligned-windows-aarch64-setup.exe", sha("1")],
      ["superaligned-windows-aarch64.msi", sha("2")],
    ],
  };

  for (const [target, items] of Object.entries(filesByTarget)) {
    for (const [file] of items) {
      writeFileSync(join(dir, file), file);
    }
    const lines = items.map(([file, hash], idx) =>
      idx % 2 === 1 ? `${hash.toUpperCase()} *${file}` : `${hash}  ${file}`,
    );
    writeFileSync(join(dir, `${target}.sha256`), `${lines.join("\n")}\n`);
  }
}

test("formatForFilename identifies every release artifact format", () => {
  assert.equal(formatForFilename("superaligned-darwin-arm64.tar.gz"), "tar.gz");
  assert.equal(formatForFilename("superaligned-darwin-arm64.pkg"), "pkg");
  assert.equal(formatForFilename("superaligned-linux-x86_64.deb"), "deb");
  assert.equal(formatForFilename("superaligned-linux-x86_64.rpm"), "rpm");
  assert.equal(formatForFilename("superaligned-windows-x86_64-setup.exe"), "exe");
  assert.equal(formatForFilename("superaligned-windows-x86_64.msi"), "msi");
  assert.equal(formatForFilename("superaligned-windows-x86_64.zip"), "zip");
  assert.throws(() => formatForFilename("superaligned-linux.iso"), /unrecognized/);
});

test("buildReleaseManifest emits backward-compatible assets, installers, and sorted checksums", () => {
  const dir = mkdtempSync(join(tmpdir(), "sa-manifest-"));
  try {
    populateValidDir(dir);
    const { checksumsText, manifest } = buildReleaseManifest({
      dir,
      tag: "v0.5.1",
      now: new Date("2026-12-11T09:00:00.123Z"),
    });

    assert.equal(manifest.version, "0.5.1");
    assert.equal(manifest.tag, "v0.5.1");
    assert.equal(manifest.pub_date, "2026-12-11T09:00:00Z");
    assert.deepEqual(Object.keys(manifest.assets), [...RELEASE_TARGETS]);
    assert.equal(manifest.assets["darwin-x86_64"].file, "superaligned-darwin-x86_64.tar.gz");
    assert.equal(manifest.assets["windows-aarch64"].file, "superaligned-windows-aarch64.tar.gz");
    assert.deepEqual(
      manifest.installers["windows-x86_64"].map((item) => item.format),
      ["exe", "msi", "zip"],
    );
    assert.deepEqual(
      manifest.installers["linux-aarch64"].map((item) => item.format),
      ["deb", "rpm"],
    );
    assert.deepEqual(
      manifest.installers["darwin-arm64"].map((item) => item.format),
      ["pkg"],
    );

    const lines = checksumsText.trim().split("\n");
    assert.equal(lines.length, 18);
    assert.ok(lines.includes(`${sha("d")}  superaligned-windows-x86_64-setup.exe`));
    assert.ok(lines.includes(`${sha("e")}  superaligned-windows-x86_64.msi`));
    assert.ok(lines.includes(`${sha("2")}  superaligned-darwin-arm64.pkg`));
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});

test("buildReleaseManifest rejects missing required installer formats", () => {
  const dir = mkdtempSync(join(tmpdir(), "sa-manifest-missing-"));
  try {
    populateValidDir(dir);
    writeFileSync(join(dir, "windows-x86_64.sha256"), `${sha("b")}  superaligned-windows-x86_64.tar.gz\n`);
    assert.throws(
      () => buildReleaseManifest({ dir, tag: "v0.5.1" }),
      /missing required exe installer for windows-x86_64/,
    );
  } finally {
    rmSync(dir, { recursive: true, force: true });
  }
});
