import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import test from "node:test";
import { bump, isSemver, workspaceVersion } from "./release-prepare.mjs";

const sample = `[workspace.package]
version = "0.1.0"
rust-version = "1.98.0"

[workspace.dependencies]
bfm-cli = { path = "crates/bfm-cli", version = "0.1.0" }
bfm-engine = { path = "crates/bfm-engine", version = "0.3.0" }
tokio = { version = "1.53", features = ["rt"] }
`;

test("bump rewrites the workspace version and internal crates/ path deps only", () => {
  const out = bump(sample, "0.2.0");
  assert.equal(workspaceVersion(out), "0.2.0");
  assert.match(out, /bfm-cli = \{ path = "crates\/bfm-cli", version = "0.2.0" \}/);
  assert.match(out, /rust-version = "1.98.0"/);
  assert.match(out, /tokio = \{ version = "1.53"/);
  assert.match(out, /bfm-engine = \{ path = "crates\/bfm-engine", version = "0.3.0" \}/);
});

test("isSemver", () => {
  assert.ok(isSemver("0.1.0"));
  assert.ok(isSemver("1.0.0-rc.2"));
  for (const v of ["v0.1.0", "0.1", "x"]) assert.ok(!isSemver(v));
});

test("workspaceVersion reads the real Cargo.toml", () => {
  const ver = workspaceVersion(readFileSync("Cargo.toml", "utf8"));
  assert.ok(isSemver(ver));
});

test("--check-tag exit codes", () => {
  const cur = spawnSync("node", ["scripts/release-prepare.mjs", "--current"], {
    encoding: "utf8",
  }).stdout.trim();
  const code = (tag) =>
    spawnSync("node", ["scripts/release-prepare.mjs", "--check-tag", tag], {
      encoding: "utf8",
    });
  assert.equal(code(`v${cur}`).status, 0);
  const bad = code("v999.0.0");
  assert.equal(bad.status, 1);
  assert.match(bad.stderr, /v999\.0\.0/);
  assert.match(bad.stderr, new RegExp(cur.replaceAll(".", "\\.")));
});
