#!/usr/bin/env node
// Usage: node scripts/aclp/vendor-hook.mjs /absolute/path/to/pinned-sdk-checkout
// Requires git, tar, pnpm and upstream build dependencies (installed only in a
// private temporary tree). Never changes the checkout or this repo's JS graph.
import { execFileSync } from "node:child_process";
import { copyFileSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, isAbsolute, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const PIN = "1389f3f3681bf618a9b7b6f7bed571319cef96db";
const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, "../..");
const source = process.argv[2];
if (!source || !isAbsolute(source) || process.argv.length !== 3) {
  throw new Error("Usage: node scripts/aclp/vendor-hook.mjs /absolute/path/to/pinned-sdk-checkout");
}
const temporary = mkdtempSync(join(tmpdir(), "memory-aclp-vendor-"));
try {
  // Archive the exact commit, not the checkout's potentially modified worktree.
  const archive = execFileSync("git", ["archive", "--format=tar", PIN], {
    cwd: source,
    maxBuffer: 64 * 1024 * 1024,
  });
  execFileSync("tar", ["-xf", "-", "-C", temporary], { input: archive });
  execFileSync("git", ["apply", join(here, "selective-native-provider-filter.patch")], {
    cwd: temporary,
    stdio: "inherit",
  });
  const harness = join(temporary, "packages/harness");
  copyFileSync(join(here, "memory-provider-filter.mjs"), join(harness, "src/memory-provider-filter.mjs"));
  // Pinned upstream lockfile and the same rolldown configuration/build recipe.
  // ignore-scripts matches our vendoring policy; no lifecycle code executes.
  execFileSync("pnpm", ["install", "--frozen-lockfile", "--ignore-scripts"], { cwd: temporary, stdio: "inherit" });
  // Only bundle generation is performed here, not upstream/project checks.
  execFileSync("pnpm", ["--filter", "@superaligned/aclp-harness", "exec", "rolldown", "-c", "rolldown.config.ts"], {
    cwd: temporary,
    stdio: "inherit",
  });
  const generated = readFileSync(join(harness, "dist/aclp-hook.mjs"), "utf8");
  const shebang = "#!/usr/bin/env node\n";
  if (!generated.startsWith(shebang)) throw new Error("Pinned hook build lost its shebang");
  const header =
    `// @superaligned/aclp-harness 0.1.0 from context-server-protocol ${PIN}; vendored by memory with local patch, do not edit\n` +
    "// Memory local patch: selective-native-provider-filter-v1; source scripts/aclp/memory-provider-filter.mjs; regenerate node scripts/aclp/vendor-hook.mjs\n";
  writeFileSync(
    join(root, "crates/memory-cli/assets/aclp/aclp-hook.mjs"),
    shebang + header + generated.slice(shebang.length),
  );
  const opencode = readFileSync(join(harness, "dist/aclp-opencode.js"), "utf8");
  const opencodeHeader = `// @superaligned/aclp-harness 0.1.0 from context-server-protocol ${PIN}; vendored by memory, do not edit\n`;
  writeFileSync(join(root, "crates/memory-cli/assets/aclp/aclp-opencode.js"), opencodeHeader + opencode);
} finally {
  rmSync(temporary, { recursive: true, force: true });
}
