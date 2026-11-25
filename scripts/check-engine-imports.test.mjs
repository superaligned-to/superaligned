import assert from "node:assert/strict";
import test from "node:test";
import { findImports, findManifestDeps } from "./check-engine-imports.mjs";

const P = "crates/bfm-service/src/a.rs";

test("a bfm_worker import is reported with its line", () => {
  assert.deepEqual(findImports(P, "fn f() {}\nuse bfm_worker::Worker;\n"), [`${P}:2`]);
});

test("LlmClient and create_llm_client are reported", () => {
  assert.deepEqual(findImports(P, "use x::LlmClient;\n"), [`${P}:1`]);
  assert.deepEqual(findImports(P, "let c = create_llm_client();\n"), [`${P}:1`]);
});

test("an llm module and its paths are reported", () => {
  assert.deepEqual(findImports(P, "mod llm;\n"), [`${P}:1`]);
  assert.deepEqual(findImports(P, "use crate::llm::Job;\n"), [`${P}:1`]);
});

test("a chat completions URL is reported", () => {
  assert.deepEqual(findImports(P, 'let u = "/v1/chat/completions";\n'), [`${P}:1`]);
});

test("clean source passes", () => {
  assert.deepEqual(findImports(P, "use bfm_core::log;\nfn f() {}\n"), []);
});

test("a bfm-worker manifest dependency is reported", () => {
  const m = "[dependencies]\nbfm-core = { workspace = true }\nbfm-worker = { workspace = true }\n";
  assert.deepEqual(findManifestDeps("crates/bfm-service/Cargo.toml", m), ["crates/bfm-service/Cargo.toml:3"]);
  assert.deepEqual(findManifestDeps("crates/bfm-service/Cargo.toml", "[dependencies]\nbfm-core = {}\n"), []);
});
