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

test("the embedded plugin bundles aclp-ts and imports only node: builtins", () => {
  const src = readFileSync(asset, "utf8");
  const specs = [...src.matchAll(/^\s*(?:import|export)\b[^;]*?\bfrom\s+"([^"]+)"/gmu)].map((m) => m[1]);
  assert.ok(specs.length > 0);
  assert.match(src, /memory-openclaw/u);
  assert.deepEqual(
    specs.filter((s) => !s?.startsWith("node:")),
    [],
  );
  const code = src.replace(/\/\*[\s\S]*?\*\//gu, "");
  assert.doesNotMatch(code, /\bimport\(\s*["'](?!node:)/u);
  assert.doesNotMatch(src, /\b(?:createRequire|__require)\b/u);
});
