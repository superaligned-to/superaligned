import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import test from "node:test";
import {
  bump,
  bumpWorker,
  checkTag,
  isSemver,
  RELEASE_FILES,
  workerVersion,
  workspaceVersion,
} from "./release-prepare.mjs";

const sample = `[workspace.package]
version = "0.1.0"
rust-version = "1.98.0"

[workspace.dependencies]
superaligned-cli = { path = "crates/superaligned-cli", version = "0.1.0" }
tokio = { version = "1.53", features = ["rt"] }
`;

const sampleWorker = `[package]
name = "superaligned-worker"
version = "0.1.0"
edition = "2024"
rust-version = "1.88"

[dependencies]
tokio = { version = "1.53", features = ["rt"] }
`;

test("bump rewrites the workspace version and internal crates/ path deps only", () => {
  const out = bump(sample, "0.2.0");
  assert.equal(workspaceVersion(out), "0.2.0");
  assert.match(out, /superaligned-cli = \{ path = "crates\/superaligned-cli", version = "0\.2\.0" \}/);
  assert.match(out, /rust-version = "1.98.0"/);
  assert.match(out, /tokio = \{ version = "1.53"/);
});

test("workerVersion and bumpWorker rewrite only the [package] version", () => {
  assert.equal(workerVersion(sampleWorker), "0.1.0");
  const out = bumpWorker(sampleWorker, "0.2.0");
  assert.equal(workerVersion(out), "0.2.0");
  assert.match(out, /rust-version = "1\.88"/);
  assert.match(out, /tokio = \{ version = "1\.53"/);
  assert.throws(() => workerVersion('[dependencies]\nfoo = "1"\n'), /no \[package\] version/);
});

test("checkTag verifies both workspace and worker versions", () => {
  assert.deepEqual(checkTag("v0.3.0", "0.3.0", "0.3.0"), []);
  const workerMismatch = checkTag("v0.3.0", "0.3.0", "0.2.9");
  assert.equal(workerMismatch.length, 1);
  assert.match(workerMismatch[0], /workers\/superaligned-worker\/Cargo\.toml/);
  assert.match(workerMismatch[0], /0\.2\.9/);
  const workspaceMismatch = checkTag("v0.3.0", "0.2.9", "0.3.0");
  assert.equal(workspaceMismatch.length, 1);
  assert.match(workspaceMismatch[0], /workspace version 0\.2\.9/);
  assert.equal(checkTag("v999.0.0", "0.3.0", "0.3.0").length, 2);
});

test("isSemver", () => {
  assert.ok(isSemver("0.1.0"));
  assert.ok(isSemver("1.0.0-rc.2"));
  for (const v of ["v0.1.0", "0.1", "x"]) assert.ok(!isSemver(v));
});

test("workspaceVersion and workerVersion read and match the real manifests", () => {
  const ver = workspaceVersion(readFileSync("Cargo.toml", "utf8"));
  const wver = workerVersion(readFileSync("workers/superaligned-worker/Cargo.toml", "utf8"));
  assert.ok(isSemver(ver));
  assert.ok(isSemver(wver));
  assert.equal(wver, ver);
});

test("RELEASE_FILES includes openapi contract and SDK contract copies", () => {
  assert.ok(RELEASE_FILES.includes("docs/openapi.json"));
  assert.ok(RELEASE_FILES.includes("sdks/typescript/contracts/openapi.json"));
  assert.ok(RELEASE_FILES.includes("sdks/typescript/contracts/superaligned.json"));
  assert.ok(RELEASE_FILES.includes("sdks/rust/contracts/openapi.json"));
  assert.ok(RELEASE_FILES.includes("sdks/rust/contracts/superaligned.json"));
  assert.ok(RELEASE_FILES.includes("sdks/python/contracts/openapi.json"));
  assert.ok(RELEASE_FILES.includes("sdks/python/contracts/superaligned.json"));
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
  assert.match(bad.stderr, /workers\/superaligned-worker\/Cargo\.toml/);
});
