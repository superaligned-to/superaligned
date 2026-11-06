#!/usr/bin/env node
/**
 * The Rust half of the gate: one command, a fixed order, the
 * first failure stops it.
 *
 *   fmt  -> clippy -> crates -> module-size -> test --locked -> deny
 *
 * CI runs this same command (.github/workflows/rust.yml); locally it is the
 * `check:rust` script, and the root `check:all` leaves the Rust half to this
 * one workflow. Steps print their wall-clock so a slow gate is not mistaken
 * for a hang (the runbook records the expected delta).
 */

import { spawnSync } from "node:child_process";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");

const STEPS = [
  ["fmt", ["cargo", "fmt", "--all", "--check"]],
  [
    "clippy",
    [
      "cargo",
      "clippy",
      "--workspace",
      "--all-targets",
      "--locked",
      "--",
      "-D",
      "warnings",
    ],
  ],
  ["crates", ["node", join(root, "scripts", "check-crates.mjs")]],
  // Covers apps/, crates/ and scripts/ (one 1500-line ceiling).
  ["module-size", ["node", join(root, "scripts", "check-module-size.mjs")]],
  ["test", ["cargo", "test", "--workspace", "--locked"]],
  ["deny", ["cargo", "deny", "check"]],
];

const started = Date.now();
for (const [name, [cmd, ...args]] of STEPS) {
  const stepStart = Date.now();
  const res = spawnSync(cmd, args, { cwd: root, stdio: "inherit" });
  const seconds = ((Date.now() - stepStart) / 1000).toFixed(1);
  if (res.error || res.status !== 0) {
    console.error(`check:rust  failed at ${name} (${seconds}s)`);
    process.exit(res.status ?? 1);
  }
  console.log(`check:rust  ${name} ok (${seconds}s)`);
}
console.log(`check:rust  ok - ${STEPS.length} steps in ${((Date.now() - started) / 1000).toFixed(1)}s`);
