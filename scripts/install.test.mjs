import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { chmodSync, existsSync, mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";

const script = resolve(import.meta.dirname, "..", "install.sh");
const archive = "superaligned-linux-x86_64.tar.gz";

function install(t, { uid, env = {}, configured = false }) {
  const tmp = mkdtempSync(join(tmpdir(), "install-"));
  t.after(() => rmSync(tmp, { recursive: true, force: true }));
  const [bin, home, release] = ["bin", "home", "release"].map((name) => join(tmp, name));
  for (const dir of [bin, home, release]) mkdirSync(dir);
  const executable = (path, body) => {
    writeFileSync(path, `#!/bin/sh\n${body}\n`);
    chmodSync(path, 0o755);
  };
  executable(join(bin, "id"), `echo ${uid}`);
  executable(join(bin, "uname"), 'case "$1" in -s) echo Linux ;; *) echo x86_64 ;; esac');
  executable(join(release, "superaligned"), 'echo "ran $*"');
  assert.equal(spawnSync("tar", ["-czf", join(release, archive), "-C", release, "superaligned"]).status, 0);
  const digest = createHash("sha256")
    .update(readFileSync(join(release, archive)))
    .digest("hex");
  writeFileSync(join(release, "checksums.txt"), `${digest}  ${archive}\n`);
  if (configured) {
    mkdirSync(join(home, ".superaligned"));
    writeFileSync(join(home, ".superaligned", "config.toml"), "");
  }
  const run = spawnSync("sh", [script], {
    cwd: home,
    env: {
      PATH: `${bin}:${process.env.PATH}`,
      HOME: home,
      SUPERALIGNED_RELEASE_BASE_URL: `file://${release}`,
      ...env,
    },
    encoding: "utf8",
  });
  return { ...run, installed: existsSync(join(home, ".local", "bin", "superaligned")) };
}

test("root stops before anything is installed and sees the ways that work", (t) => {
  const run = install(t, { uid: 0 });
  assert.equal(run.status, 1);
  assert.equal(run.installed, false);
  for (const way of [
    "normal user",
    "SUPERALIGNED_NO_PROMPT=1",
    "init --cloud",
    "init --docker",
    "init --database-url <url>",
  ])
    assert.ok(run.stderr.includes(way), run.stderr);
});

test("root installs when setup does not need the local database", (t) => {
  const skipped = install(t, { uid: 0, env: { SUPERALIGNED_NO_PROMPT: "1" } });
  assert.equal(skipped.status, 0, skipped.stderr);
  assert.equal(skipped.installed, true);
  assert.match(skipped.stdout, /skipping init/);
  for (const options of [{ configured: true }, { env: { SUPERALIGNED_DATABASE_URL: "postgres://db/x" } }]) {
    const run = install(t, { uid: 0, ...options });
    assert.equal(run.status, 0, run.stderr);
    assert.match(run.stdout, /ran init --yes --connect/);
  }
});

test("a normal user installs and runs setup", (t) => {
  const run = install(t, { uid: 1000 });
  assert.equal(run.status, 0, run.stderr);
  assert.match(run.stdout, /ran init --yes --connect/);
});
