import assert from "node:assert/strict";
import test from "node:test";
import { checkGateEnvironment, gateSteps } from "./check-all.mjs";

const environment = {
  MEMORY_TEST_DATABASE_URL: "postgres://localhost/native_test",
  MEMORY_TEST_PORTABLE_DATABASE_URL: "postgres://localhost/portable_test",
  MEMORY_TEST_REDIS_URL: "redis://localhost:6379/15",
};

test("the full gate requires every external service and an unprivileged supported host", () => {
  assert.deepEqual(checkGateEnvironment(environment, { uid: 501, platform: "darwin", arch: "arm64" }), []);
  for (const variable of Object.keys(environment)) {
    const incomplete = { ...environment, [variable]: "" };
    assert.ok(
      checkGateEnvironment(incomplete, { uid: 501, platform: "darwin", arch: "arm64" }).some((error) =>
        error.includes(variable),
      ),
    );
  }
  assert.ok(
    checkGateEnvironment(environment, { uid: 0, platform: "linux", arch: "x64" }).some((error) =>
      error.includes("root"),
    ),
  );
  assert.ok(
    checkGateEnvironment(environment, { uid: 501, platform: "win32", arch: "x64" }).some((error) =>
      error.includes("embedded"),
    ),
  );
});

test("native and portable mode require distinct database endpoints", () => {
  assert.ok(
    checkGateEnvironment(
      { ...environment, MEMORY_TEST_PORTABLE_DATABASE_URL: environment.MEMORY_TEST_DATABASE_URL },
      { uid: 501, platform: "linux", arch: "x64" },
    ).some((error) => error.includes("distinct")),
  );
});

test("the gate orders format and lint, types, builds, guards and all test lanes", () => {
  const steps = gateSteps(environment);
  const names = steps.map((step) => step.name);
  assert.ok(names.indexOf("biome") < names.indexOf("typescript"));
  assert.ok(names.indexOf("typescript") < names.indexOf("javascript-build"));
  assert.ok(names.indexOf("javascript-build") < names.indexOf("structural-guards"));
  assert.ok(names.indexOf("structural-guards") < names.indexOf("guard-tests"));
  for (const lane of [
    "ui-tests",
    "integrations",
    "rust-default",
    "rust-minimal",
    "rust-all-features",
    "postgres-portable",
  ]) {
    assert.ok(names.includes(lane), `${lane} must remain in the full gate`);
  }
  for (const lane of ["rust-default", "rust-minimal", "rust-all-features"]) {
    const step = steps.find((candidate) => candidate.name === lane);
    assert.equal(step.env.MEMORY_TEST_EMBEDDED_PG, "1");
    assert.equal(step.env.MEMORY_TEST_PG_VECTOR_MODE, "native");
  }
  const portable = steps.find((step) => step.name === "postgres-portable");
  assert.equal(portable.env.MEMORY_TEST_DATABASE_URL, environment.MEMORY_TEST_PORTABLE_DATABASE_URL);
  assert.equal(portable.env.MEMORY_TEST_PG_VECTOR_MODE, "portable");
  assert.ok(portable.command.includes("contract_pg_round_trip"));
  assert.ok(portable.command.includes("contract_stored_graph"));
  assert.ok(portable.command.includes("service_vectors_by_driver"));
});

test("committed bundle freshness is checked without writing before workspace builds", () => {
  const steps = gateSteps(environment);
  const freshnessIndex = steps.findIndex((step) => step.name === "committed-bundle-freshness");
  const buildIndex = steps.findIndex((step) => step.name === "javascript-build");
  assert.ok(freshnessIndex >= 0, "a committed bundle must be compared before any build can overwrite it");
  assert.ok(freshnessIndex < buildIndex);
  assert.deepEqual(steps[freshnessIndex].command, [
    "pnpm",
    "--filter",
    "@superaligned-to/memory-openclaw",
    "exec",
    "tsx",
    "--test",
    "test/bundle.test.ts",
  ]);
});
