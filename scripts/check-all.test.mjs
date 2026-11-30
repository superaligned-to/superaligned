import assert from "node:assert/strict";
import test from "node:test";
import { checkEnvironment, checkSteps } from "./check-all.mjs";

const environment = { BFM_TEST_DATABASE_URL: "postgres://localhost/bfm_test" };

test("the full check run requires the test database and an unprivileged user", () => {
  assert.deepEqual(checkEnvironment(environment, { uid: 501 }), []);
  assert.ok(
    checkEnvironment({ BFM_TEST_DATABASE_URL: "" }, { uid: 501 }).some((e) => e.includes("BFM_TEST_DATABASE_URL")),
  );
  assert.ok(checkEnvironment(environment, { uid: 0 }).some((e) => e.includes("root")));
});

test("the check run orders format and lint, builds, guards and tests", () => {
  const names = checkSteps().map((step) => step.name);
  assert.ok(names.indexOf("biome") < names.indexOf("clippy"));
  assert.ok(names.indexOf("rust-build") < names.indexOf("structural-guards"));
  assert.ok(names.indexOf("structural-guards") < names.indexOf("guard-tests"));
  assert.equal(names.at(-1), "rust-test");
});
