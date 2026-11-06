import assert from "node:assert/strict";
import test from "node:test";
import { checkModuleSize, countLines, EXTS, MAX_LINES } from "./check-module-size.mjs";

test("GEN-EP-006 preserves the 1500 nonblank-line ceiling", () => {
  assert.equal(MAX_LINES, 1500);
  assert.deepEqual(EXTS, [".ts", ".tsx", ".mts", ".cts", ".mjs", ".js", ".rs"]);
});

test("all nonblank lines count, including comments and shebangs", () => {
  assert.equal(countLines("#!/usr/bin/env node\n// comment\n/* comment\n * body\n */\nconst x = 1;\n"), 6);
});

test("blank lines do not change either boundary", () => {
  const source = Array(MAX_LINES).fill("// a nonblank line").join("\n");
  for (const text of [source, `\n \t\n${source.replaceAll("\n", "\n \t\n")}\n\n`]) {
    assert.equal(countLines(text), MAX_LINES);
    assert.equal(checkModuleSize([{ path: "apps/ui/src/a.tsx", lines: countLines(text) }]).ok, true);
    const result = checkModuleSize([{ path: "apps/ui/src/a.tsx", lines: countLines(`${text}\n// one more`) }]);
    assert.equal(result.ok, false);
    assert.match(result.errors[0], /1501 nonblank lines.*1500/);
  }
});

test("only explicit external and generated paths are exempt", () => {
  for (const path of [
    "vendor/aclp-rust/src/lib.rs",
    "apps/openclaw/vendor/aclp-sdk.mjs",
    "crates/memory-cli/assets/aclp/aclp-hook.mjs",
    "crates/memory-cli/assets/openclaw/index.mjs",
  ]) {
    assert.equal(checkModuleSize([{ path, lines: MAX_LINES + 1 }]).ok, true, path);
  }
  for (const path of [
    "apps/ui/vendor/owned.ts",
    "apps/openclaw/vendor/owned.mjs",
    "apps/openclaw/vendor/aclp-sdk.mjs.extra.mjs",
    "vendor/unknown/src/lib.rs",
    "apps/ui/src/generated.ts",
    "crates/memory-core/src/assets/source.rs",
    "crates/memory-cli/assets/native/omp.mjs",
  ]) {
    assert.equal(checkModuleSize([{ path, lines: MAX_LINES + 1 }]).ok, false, path);
  }
});

test("largest module ignores excluded vendor and generated source", () => {
  const result = checkModuleSize([
    { path: "vendor/aclp-rust/src/lib.rs", lines: 2000 },
    { path: "scripts/a.mjs", lines: 4 },
  ]);
  assert.deepEqual(result.largest, { path: "scripts/a.mjs", lines: 4 });
});
