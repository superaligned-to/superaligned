#!/usr/bin/env node
import { spawnSync } from "node:child_process";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");

// GEN-EP-009/010: tests that return early without infrastructure must not make
// a local run greener than CI. Dedicated native and portable databases are
// required because PG_VECTOR_MODE asserts the server's mode; it cannot set it.
export function checkGateEnvironment(environment, host) {
  const errors = [];
  for (const variable of ["MEMORY_TEST_DATABASE_URL", "MEMORY_TEST_PORTABLE_DATABASE_URL", "MEMORY_TEST_REDIS_URL"]) {
    if (!environment[variable]?.trim())
      errors.push(`${variable} is required; use disposable test infrastructure (CONTRIBUTING.md)`);
  }
  if (
    environment.MEMORY_TEST_DATABASE_URL === environment.MEMORY_TEST_PORTABLE_DATABASE_URL &&
    environment.MEMORY_TEST_DATABASE_URL
  ) {
    errors.push("Native pgvector and portable PostgreSQL require distinct database endpoints");
  }
  if (host.uid === 0)
    errors.push("Run as a normal user: root skips filesystem permission coverage and cannot run embedded initdb");
  if (!["darwin", "linux"].includes(host.platform) || !["arm64", "x64"].includes(host.arch)) {
    errors.push("The full gate requires embedded PostgreSQL support: macOS 15+ or Linux, arm64 or x64");
  }
  return errors;
}

export function gateSteps(environment) {
  const native = { MEMORY_TEST_PG_VECTOR_MODE: "native", MEMORY_TEST_EMBEDDED_PG: "1" };
  return [
    { name: "biome", command: ["pnpm", "check:format"] },
    { name: "rust-format", command: ["cargo", "fmt", "--all", "--check"] },
    {
      name: "clippy",
      command: [
        "cargo",
        "clippy",
        "--workspace",
        "--all-targets",
        "--all-features",
        "--locked",
        "--",
        "-D",
        "warnings",
      ],
    },
    { name: "typescript", command: ["pnpm", "check:types"] },
    {
      name: "rust-minimal-check",
      command: ["cargo", "check", "--workspace", "--all-targets", "--no-default-features", "--locked"],
    },
    {
      name: "rust-all-features-check",
      command: ["cargo", "check", "--workspace", "--all-targets", "--all-features", "--locked"],
    },
    // The package build rewrites a committed CLI asset. Compare the existing
    // asset against non-writing Rolldown output first, or stale bundles pass.
    {
      name: "committed-bundle-freshness",
      command: ["pnpm", "--filter", "@superaligned-to/memory-openclaw", "exec", "tsx", "--test", "test/bundle.test.ts"],
    },
    { name: "javascript-build", command: ["pnpm", "build"] },
    { name: "rust-build", command: ["cargo", "build", "--workspace", "--locked"] },
    {
      name: "rust-docs",
      command: ["cargo", "doc", "--workspace", "--no-deps", "--locked"],
      env: { RUSTDOCFLAGS: "-D warnings" },
    },
    { name: "structural-guards", command: ["pnpm", "check:guards"] },
    { name: "advisories-and-licenses", command: ["cargo", "deny", "check"] },
    { name: "guard-tests", command: ["pnpm", "test:guards"] },
    { name: "ui-tests", command: ["pnpm", "--filter", "memory-ui", "test"] },
    { name: "integrations", command: ["pnpm", "check:integrations"] },
    { name: "rust-default", command: ["cargo", "test", "--workspace", "--locked"], env: native },
    {
      name: "rust-minimal",
      command: ["cargo", "test", "--workspace", "--no-default-features", "--locked"],
      env: native,
    },
    { name: "rust-all-features", command: ["cargo", "test", "--workspace", "--all-features", "--locked"], env: native },
    {
      name: "postgres-portable",
      command: [
        "cargo",
        "test",
        "--locked",
        "-p",
        "memory-tests",
        "--test",
        "contract_pg_vectors",
        "--test",
        "contract_pg_round_trip",
        "--test",
        "contract_stored_graph",
        "--test",
        "service_vectors_by_driver",
      ],
      env: {
        MEMORY_TEST_DATABASE_URL: environment.MEMORY_TEST_PORTABLE_DATABASE_URL,
        MEMORY_TEST_PG_VECTOR_MODE: "portable",
      },
    },
  ];
}

if (process.argv[1] && fileURLToPath(import.meta.url) === resolve(process.argv[1])) {
  const errors = checkGateEnvironment(process.env, {
    uid: process.getuid?.(),
    platform: process.platform,
    arch: process.arch,
  });
  if (errors.length > 0) {
    for (const error of errors) console.error(`check:all  ${error}`);
    process.exit(1);
  }

  const started = Date.now();
  for (const step of gateSteps(process.env)) {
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
