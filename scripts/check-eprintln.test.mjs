import assert from "node:assert/strict";
import test from "node:test";
import { findEprintln, isTestFile, stripTestMods } from "./check-eprintln.mjs";

test("an eprintln! in non-test code is reported with its line", () => {
  const src = 'fn f() {\n    eprintln!("x");\n}\n';
  assert.deepEqual(findEprintln("crates/bfm-service/src/a.rs", src), ["crates/bfm-service/src/a.rs:2"]);
});

test("inline cfg(test) modules are skipped, with nested braces", () => {
  const src =
    '#[cfg(test)]\nmod t {\n    fn f() {\n        eprintln!("x");\n    }\n}\nfn g() {\n    eprintln!("y");\n}\n';
  assert.equal(stripTestMods(src).split("\n").length, src.split("\n").length);
  assert.deepEqual(findEprintln("crates/bfm-store/src/a.rs", src), ["crates/bfm-store/src/a.rs:8"]);
});

test("test files and directories are skipped", () => {
  assert.ok(isTestFile("crates/bfm-store/src/postgres_tests.rs"));
  assert.ok(isTestFile("crates/bfm-store/src/tests.rs"));
  assert.ok(isTestFile("crates/bfm-service/src/tests/a.rs"));
  assert.ok(!isTestFile("crates/bfm-service/src/a.rs"));
  assert.deepEqual(findEprintln("crates/bfm-store/src/a_tests.rs", 'eprintln!("x");'), []);
});

test("commented eprintln! is ignored", () => {
  assert.deepEqual(findEprintln("crates/bfm-store/src/a.rs", '// eprintln!("x");\n'), []);
});
