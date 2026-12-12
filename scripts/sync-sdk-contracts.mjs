#!/usr/bin/env node
import { spawnSync } from "node:child_process";
import { createHash } from "node:crypto";
import { existsSync, mkdirSync, readFileSync, writeFileSync } from "node:fs";
import { dirname, join, resolve } from "node:path";
import { fileURLToPath } from "node:url";

export const SPEC = "docs/openapi.json";
export const SOURCE = "superaligned-to/superaligned";
export const SDKS = Object.freeze(["sdks/typescript", "sdks/rust", "sdks/python"]);
const COMMIT = /^(?:[0-9a-f]{40}|uncommitted)$/;

export const sha256 = (bytes) => createHash("sha256").update(bytes).digest("hex");

export function pinFor(bytes, commit) {
  return { source: SOURCE, file: SPEC, commit, sha256: sha256(bytes) };
}

export function checkContracts({ spec, sdks }) {
  const errors = [];
  const want = sha256(spec);
  for (const [dir, { openapi, pin }] of Object.entries(sdks)) {
    if (!openapi) errors.push(`${dir}/contracts/openapi.json is missing`);
    else if (!openapi.equals(spec)) errors.push(`${dir}/contracts/openapi.json differs from ${SPEC}`);
    if (!pin) {
      errors.push(`${dir}/contracts/superaligned.json is missing or not valid JSON`);
      continue;
    }
    if (pin.source !== SOURCE) errors.push(`${dir}/contracts/superaligned.json source must be ${SOURCE}`);
    if (pin.file !== SPEC) errors.push(`${dir}/contracts/superaligned.json file must be ${SPEC}`);
    if (pin.sha256 !== want) errors.push(`${dir}/contracts/superaligned.json sha256 does not match ${SPEC}`);
    if (typeof pin.commit !== "string" || !COMMIT.test(pin.commit)) {
      errors.push(`${dir}/contracts/superaligned.json commit must be a full commit hash or "uncommitted"`);
    }
  }
  return errors;
}

function lastCommit(root) {
  const res = spawnSync("git", ["log", "-1", "--format=%H", "--", SPEC], { cwd: root, encoding: "utf8" });
  const hash = res.status === 0 ? res.stdout.trim() : "";
  return COMMIT.test(hash) ? hash : "uncommitted";
}

function readPin(path) {
  try {
    return JSON.parse(readFileSync(path, "utf8"));
  } catch {
    return null;
  }
}

function readSdks(root) {
  return Object.fromEntries(
    SDKS.map((dir) => {
      const openapi = join(root, dir, "contracts", "openapi.json");
      return [
        dir,
        {
          openapi: existsSync(openapi) ? readFileSync(openapi) : null,
          pin: readPin(join(root, dir, "contracts", "superaligned.json")),
        },
      ];
    }),
  );
}

if (process.argv[1] && fileURLToPath(import.meta.url) === resolve(process.argv[1])) {
  const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
  const spec = readFileSync(join(root, SPEC));
  if (process.argv.includes("--check")) {
    const errors = checkContracts({ spec, sdks: readSdks(root) });
    if (errors.length > 0) {
      for (const error of errors) console.error(`sync-sdk-contracts  ${error}`);
      console.error("sync-sdk-contracts  run: node scripts/sync-sdk-contracts.mjs");
      process.exit(1);
    }
    console.log(`sync-sdk-contracts  ok - ${SDKS.length} SDKs match ${SPEC}`);
  } else {
    const pin = `${JSON.stringify(pinFor(spec, lastCommit(root)), null, 2)}\n`;
    for (const dir of SDKS) {
      mkdirSync(join(root, dir, "contracts"), { recursive: true });
      writeFileSync(join(root, dir, "contracts", "openapi.json"), spec);
      writeFileSync(join(root, dir, "contracts", "superaligned.json"), pin);
    }
    console.log(`sync-sdk-contracts  wrote ${SDKS.length} SDK contracts from ${SPEC}`);
  }
}
