import assert from "node:assert/strict";
import test from "node:test";
import { checkModuleSize, countLines, MAX_LINES } from "./check-module-size.mjs";

test("all nonblank lines count, including comments and shebangs", () => {
  assert.equal(countLines("#!/usr/bin/env node\n// comment\n/* comment\n * body\n */\nconst x = 1;\n"), 6);
});

test("blank lines do not change either boundary", () => {
  const source = Array(MAX_LINES).fill("// a nonblank line").join("\n");
  for (const text of [source, `\n \t\n${source.replaceAll("\n", "\n \t\n")}\n\n`]) {
    assert.equal(countLines(text), MAX_LINES);
    assert.equal(checkModuleSize([{ path: "scripts/a.mjs", lines: countLines(text) }]).ok, true);
    const result = checkModuleSize([{ path: "scripts/a.mjs", lines: countLines(`${text}\n// one more`) }]);
    assert.equal(result.ok, false);
    assert.match(result.errors[0], /1501 nonblank lines.*1500/);
  }
});

test("largest module is reported", () => {
  const result = checkModuleSize([
    { path: "crates/superaligned-cli/src/a.rs", lines: 20 },
    { path: "scripts/a.mjs", lines: 4 },
  ]);
  assert.deepEqual(result.largest, { path: "crates/superaligned-cli/src/a.rs", lines: 20 });
});
