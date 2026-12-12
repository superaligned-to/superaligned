import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { chmodSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";

const script = resolve(import.meta.dirname, "..", "packaging", "linux", "build-packages.sh");

test("deb prerelease versions sort below the final release", () => {
  const tmp = mkdtempSync(join(tmpdir(), "pkg-"));
  const bin = join(tmp, "bin");
  const stage = join(tmp, "stage");
  const out = join(tmp, "out");
  mkdirSync(bin);
  mkdirSync(stage);
  for (const b of ["superaligned", "aclp-hook", "superaligned-worker"]) {
    writeFileSync(join(stage, b), "");
  }
  const stub = (name, body) => {
    writeFileSync(join(bin, name), `#!/bin/sh\n${body}\n`);
    chmodSync(join(bin, name), 0o755);
  };
  stub("dpkg-deb", '[ "$1" = --root-owner-group ] && cp "$3/DEBIAN/control" "$4"\nexit 0');
  stub("rpmbuild", "exit 1");
  spawnSync("sh", [script, "0.6.0-rc.1", "linux-x86_64", stage, out], {
    env: { ...process.env, PATH: `${bin}:${process.env.PATH}` },
    encoding: "utf8",
  });
  const control = readFileSync(join(out, "superaligned-linux-x86_64.deb"), "utf8");
  rmSync(tmp, { recursive: true });
  assert.match(control, /^Version: 0\.6\.0~rc\.1$/m);
});
