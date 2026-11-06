#!/usr/bin/env node
import { readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";

export const MAX_LINES = 1500;
// GEN-EP-006: count every nonblank formatted line, including comments.
// Whitespace-only lines never count; preserve readable grouping.
export const EXTS = [".ts", ".tsx", ".mts", ".cts", ".mjs", ".js", ".rs"];
const ROOTS = ["apps", "crates", "scripts"];
const SKIP = ["node_modules", "target", "dist", "build"];
// External snapshots have separate immutable provenance checks. Only these
// generated bundles are exempt; authored native adapters remain in scope.
export const EXCLUDED_PATHS = [
  "vendor/aclp-rust/",
  "apps/openclaw/vendor/aclp-sdk.mjs",
  "crates/memory-cli/assets/aclp/aclp-hook.mjs",
  "crates/memory-cli/assets/aclp/aclp-opencode.js",
  "crates/memory-cli/assets/openclaw/index.mjs",
];

export function countLines(source) {
  return source.split("\n").filter((line) => line.trim() !== "").length;
}

export function checkModuleSize(files) {
  const authored = files.filter(
    (file) => !EXCLUDED_PATHS.some((path) => (path.endsWith("/") ? file.path.startsWith(path) : file.path === path)),
  );
  const errors = authored
    .filter((file) => file.lines > MAX_LINES)
    .map(
      (file) =>
        `${file.path} is ${file.lines} nonblank lines, over the ${MAX_LINES}-nonblank-line ceiling (GEN-EP-006)`,
    );
  const largest = authored.reduce((a, b) => (b.lines > (a?.lines ?? -1) ? b : a), undefined);
  return { ok: errors.length === 0, errors, largest };
}

function walk(dir, base, acc) {
  let entries;
  try {
    entries = readdirSync(dir);
  } catch {
    return acc;
  }
  for (const entry of entries) {
    if (SKIP.includes(entry) || entry.startsWith(".")) continue;
    const full = join(dir, entry);
    if (statSync(full).isDirectory()) walk(full, base, acc);
    else if (EXTS.some((e) => entry.endsWith(e))) {
      acc.push({ path: relative(base, full), lines: countLines(readFileSync(full, "utf8")) });
    }
  }
  return acc;
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const root = join(dirname(fileURLToPath(import.meta.url)), "..");
  const files = ROOTS.flatMap((dir) => walk(join(root, dir), root, []));
  const { ok, errors, largest } = checkModuleSize(files);
  if (!ok) {
    for (const e of errors) console.error(`check:module-size  ${e}`);
    process.exit(1);
  }
  console.log(
    `check:module-size  ok - ${files.length} files, largest ${largest?.path ?? "none"} at ${largest?.lines ?? 0} nonblank lines`,
  );
}
