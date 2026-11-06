#!/usr/bin/env node
import { readFileSync, readdirSync, statSync } from "node:fs";
import { join, dirname, relative } from "node:path";
import { fileURLToPath } from "node:url";

export const MAX_LINES = 1500;
// One ceiling for the authored source of the repository: the TS workspaces, the
// scripts, and the Rust crates, all walked from the repository root.
export const EXTS = [".ts", ".mts", ".mjs", ".js", ".rs"];
const ROOTS = ["apps", "crates", "scripts"];
const SKIP = ["node_modules", "target", "dist", "build"];
// Generated bundles are checked in on purpose and carry their own "do not
// edit" header: `crates/*/assets/**` and any `vendor/**` tree are build
// output, not authored source, so the ceiling does not apply to them.
const BUNDLES = /(^|\/)vendor\/|^crates\/[^/]+\/assets\//;

/** Lines that carry code: blank lines and comment-only lines are not code. */
export function countLines(source) {
  return source.split("\n").filter((line) => {
    const text = line.trim();
    return (
      text !== "" &&
      !text.startsWith("//") &&
      !text.startsWith("/*") &&
      !text.startsWith("*") &&
      !text.startsWith("#!")
    );
  }).length;
}

export function checkModuleSize(files) {
  const errors = files
    .filter((f) => f.lines > MAX_LINES && !BUNDLES.test(f.path))
    .map((f) => `${f.path} is ${f.lines} lines, over the ${MAX_LINES}-line ceiling`);
  const largest = files.reduce((a, b) => (b.lines > (a?.lines ?? -1) ? b : a), undefined);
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
    `check:module-size  ok - ${files.length} files, largest ${largest?.path ?? "none"} at ${largest?.lines ?? 0} lines`,
  );
}
