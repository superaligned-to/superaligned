#!/usr/bin/env node
import { spawnSync } from "node:child_process";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");

function checkEnvironment(environment, host) {
  const errors = [];
  if (!environment.SUPERALIGNED_TEST_DATABASE_URL?.trim())
    errors.push("SUPERALIGNED_TEST_DATABASE_URL is required: a disposable PostgreSQL database (CONTRIBUTING.md)");
  if (host.uid === 0) errors.push("Run as a normal user: root skips filesystem permission coverage");
  return errors;
}

function checkSteps() {
  return [
    { name: "comments", command: ["pnpm", "check:comments"] },
    { name: "biome", command: ["pnpm", "check:format"] },
    { name: "rust-format", command: ["cargo", "fmt", "--all", "--check"] },
    {
      name: "clippy",
      command: ["cargo", "clippy", "--workspace", "--all-targets", "--locked", "--", "-D", "warnings"],
    },
    { name: "rust-build", command: ["cargo", "build", "--workspace", "--locked"] },
    {
      name: "rust-docs",
      command: ["cargo", "doc", "--workspace", "--no-deps", "--locked"],
      env: { RUSTDOCFLAGS: "-D warnings" },
    },
    { name: "structural-guards", command: ["pnpm", "check:guards"] },
    { name: "advisories-and-licenses", command: ["cargo", "deny", "check"] },
    {
      name: "worker-advisories-and-licenses",
      command: [
        "cargo",
        "deny",
        "--manifest-path",
        "workers/default/Cargo.toml",
        "--config",
        "deny.toml",
        "--locked",
        "check",
        "advisories",
        "licenses",
        "sources",
      ],
    },
    { name: "guard-tests", command: ["pnpm", "test:guards"] },
    { name: "rust-test", command: ["cargo", "test", "--workspace", "--locked"] },
  ];
}

if (process.argv[1] && fileURLToPath(import.meta.url) === resolve(process.argv[1])) {
  const errors = checkEnvironment(process.env, { uid: process.getuid?.() });
  if (errors.length > 0) {
    for (const error of errors) console.error(`check:all  ${error}`);
    process.exit(1);
  }

  const started = Date.now();
  for (const step of checkSteps()) {
    console.log(`check:all  ${step.name}`);
    const [command, ...args] = step.command;
    const result = spawnSync(command, args, { cwd: root, env: { ...process.env, ...step.env }, stdio: "inherit" });
    if (result.error || result.status !== 0) {
      console.error(`check:all  failed at ${step.name}${result.error ? `: ${result.error.message}` : ""}`);
      process.exit(result.status ?? 1);
    }
  }
  console.log(`check:all  complete (${((Date.now() - started) / 1000).toFixed(1)}s)`);
}
