#!/usr/bin/env node
import { readdirSync, readFileSync, statSync } from "node:fs";
import { dirname, join, relative } from "node:path";
import { fileURLToPath } from "node:url";

export const ENGINE_CRATES = ["bfm-core", "bfm-store", "bfm-service"];

export const FORBIDDEN = [
  /\bbfm_worker\b/,
  /\bLlmClient\b/,
  /\bcreate_llm_client\b/,
  /\bmod\s+llm\b/,
  /::llm::/,
  /chat\/completions/,
];

export function findImports(path, src) {
  return src.split("\n").flatMap((line, i) => (FORBIDDEN.some((re) => re.test(line)) ? [`${path}:${i + 1}`] : []));
}

export function findManifestDeps(path, text) {
  return text.split("\n").flatMap((line, i) => (/^\s*bfm-worker\b/.test(line) ? [`${path}:${i + 1}`] : []));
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
  const hits = ENGINE_CRATES.flatMap((name) => {
    const dir = join(root, "crates", name);
    const manifest = join(dir, "Cargo.toml");
    return [
      ...findManifestDeps(relative(root, manifest), readFileSync(manifest, "utf8")),
      ...walk(dir, []).flatMap((f) => findImports(relative(root, f), readFileSync(f, "utf8"))),
    ];
  });
  if (hits.length > 0) {
    for (const h of hits) console.error(`check:engine-imports  ${h} reaches the worker or the LLM client`);
    process.exit(1);
  }
  console.log("check:engine-imports  ok");
}
