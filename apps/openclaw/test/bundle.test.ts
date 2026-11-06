import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { rolldown } from "rolldown";
import { input, output as out } from "../rolldown.config.ts";

const root = fileURLToPath(new URL("..", import.meta.url));
const asset = fileURLToPath(new URL("../../../crates/memory-cli/assets/openclaw/index.mjs", import.meta.url));

test("the embedded plugin is a fresh build of src/index.ts", async () => {
  const b = await rolldown({ ...input, cwd: root });
  const { output } = await b.generate(out);
  await b.close();
  assert.equal(output.length, 1);
  assert.equal(
    output[0]?.code,
    readFileSync(asset, "utf8"),
    "run: pnpm --filter @superaligned-to/memory-openclaw build",
  );
});

test("the embedded plugin imports only node: builtins", () => {
  const src = readFileSync(asset, "utf8");
  const specs = [...src.matchAll(/^\s*(?:import|export)\b[^;]*?\bfrom\s+"([^"]+)"/gmu)].map((m) => m[1]);
  assert.ok(specs.length > 0);
  assert.deepEqual(
    specs.filter((s) => !s?.startsWith("node:")),
    [],
  );
  assert.doesNotMatch(src, /\bimport\(\s*["'](?!node:)/u);
  assert.doesNotMatch(src, /\brequire\(/u);
});

test("the vendored SDK names its pinned protocol commit", () => {
  const head = readFileSync(new URL("../vendor/aclp-sdk.mjs", import.meta.url), "utf8").split("\n")[0];
  assert.match(head ?? "", /context-server-protocol 1389f3f/u);
});
