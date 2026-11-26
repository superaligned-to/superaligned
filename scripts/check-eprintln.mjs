#!/usr/bin/env node
import { readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";

export const ROOTS = [
  "crates/bfm-service/src",
  "crates/bfm-memory/src",
  "crates/bfm-worker/src",
  "crates/bfm-store/src",
];

const blank = (s) => s.replace(/[^\n]/g, " ");

export function stripTestMods(src) {
  const re = /#\[cfg\(test\)\]\s*(?:pub\s+)?mod\s+\w+\s*\{/g;
  let out = "";
  let last = 0;
  for (const m of src.matchAll(re)) {
    if (m.index < last) continue;
    let depth = 1;
    let i = m.index + m[0].length;
    while (i < src.length && depth > 0) {
      if (src[i] === "{") depth++;
      else if (src[i] === "}") depth--;
      i++;
    }
    out += src.slice(last, m.index) + blank(src.slice(m.index, i));
    last = i;
  }
  return out + src.slice(last);
}

export function isTestFile(path) {
  const parts = path.split("/");
  const name = parts[parts.length - 1];
  return name === "tests.rs" || name.endsWith("_tests.rs") || parts.slice(0, -1).includes("tests");
}

export function findEprintln(path, src) {
  if (isTestFile(path)) return [];
  return stripTestMods(src)
    .split("\n")
    .flatMap((line, i) => (/\beprintln!/.test(line.replace(/\/\/.*$/, "")) ? [`${path}:${i + 1}`] : []));
}

function walk(dir, acc) {
  for (const entry of readdirSync(dir)) {
    const full = join(dir, entry);
    if (statSync(full).isDirectory()) walk(full, acc);
    else if (entry.endsWith(".rs")) acc.push(full);
  }
  return acc;
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const root = join(dirname(fileURLToPath(import.meta.url)), "..");
  const hits = ROOTS.flatMap((dir) => walk(join(root, dir), [])).flatMap((f) =>
    findEprintln(relative(root, f), readFileSync(f, "utf8")),
  );
  if (hits.length > 0) {
    for (const h of hits) console.error(`check:eprintln  ${h} uses eprintln!; call bfm_core::log instead`);
    process.exit(1);
  }
  console.log("check:eprintln  ok");
}
