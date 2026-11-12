import assert from "node:assert/strict";
import test from "node:test";
import { checkContracts, pinFor, SDKS, SOURCE, SPEC, sha256 } from "./sync-sdk-contracts.mjs";

const spec = Buffer.from('{"openapi":"3.1.0"}\n');
const commit = "a".repeat(40);
const sdk = (over = {}) => ({ openapi: spec, pin: pinFor(spec, commit), ...over });
const all = (over = {}) => Object.fromEntries(SDKS.map((dir) => [dir, sdk(over)]));

test("the SDK list is the three published trees", () => {
  assert.deepEqual([...SDKS], ["sdks/typescript", "sdks/rust", "sdks/python"]);
});

test("a pin records the source, the spec path and the hash", () => {
  assert.deepEqual(pinFor(spec, commit), { source: SOURCE, file: SPEC, commit, sha256: sha256(spec) });
});

test("matching copies pass", () => {
  assert.deepEqual(checkContracts({ spec, sdks: all() }), []);
});

test("a different copy of the spec fails", () => {
  const errors = checkContracts({ spec, sdks: all({ openapi: Buffer.from("{}") }) });
  assert.equal(errors.length, SDKS.length);
  assert.match(errors[0], /differs from docs\/openapi\.json/);
});

test("a missing copy or pin fails", () => {
  const errors = checkContracts({ spec, sdks: { "sdks/rust": { openapi: null, pin: null } } });
  assert.equal(errors.length, 2);
});

test("a stale hash, source, file or commit fails", () => {
  for (const pin of [
    { ...pinFor(spec, commit), sha256: "0".repeat(64) },
    { ...pinFor(spec, commit), source: "other/repo" },
    { ...pinFor(spec, commit), file: "openapi.json" },
    { ...pinFor(spec, commit), commit: "44de543" },
  ]) {
    assert.equal(checkContracts({ spec, sdks: { "sdks/python": sdk({ pin }) } }).length, 1);
  }
});

test("a file that is not committed yet still passes", () => {
  assert.deepEqual(checkContracts({ spec, sdks: { "sdks/python": sdk({ pin: pinFor(spec, "uncommitted") }) } }), []);
});
