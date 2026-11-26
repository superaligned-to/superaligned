#!/usr/bin/env node
import { readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";

const TARGETS = [
  { dir: "crates/bfm-server/src", allow: ["crates/bfm-server/src/local.rs"] },
  { dir: "crates/bfm-worker/src", allow: [] },
];

function walk(dir, acc) {
  for (const entry of readdirSync(dir)) {
    const full = join(dir, entry);
    if (statSync(full).isDirectory()) walk(full, acc);
    else if (entry.endsWith(".rs") && !entry.endsWith("_tests.rs") && entry !== "tests.rs") acc.push(full);
  }
  return acc;
}

export function findAccessFull(path, src) {
  const hits = [];
  for (const [i, line] of src.split("\n").entries()) {
    if (/^\s*#\[cfg\(test\)\]/.test(line)) break;
    if (/\bAccess::full\b/.test(line)) hits.push(`${path}:${i + 1}`);
  }
  return hits;
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const root = join(dirname(fileURLToPath(import.meta.url)), "..");
  const hits = TARGETS.flatMap(({ dir, allow }) =>
    walk(join(root, dir), []).flatMap((f) => {
      const rel = relative(root, f).replaceAll("\\", "/");
      if (allow.includes(rel)) return [];
      return findAccessFull(rel, readFileSync(f, "utf8"));
    }),
  );
  if (hits.length > 0) {
    for (const h of hits) console.error(`check:access-full  ${h} constructs Access::full`);
    process.exit(1);
  }
  console.log("check:access-full  ok");
}
