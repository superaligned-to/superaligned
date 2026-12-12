import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { SDKS, SPEC } from "./sync-sdk-contracts.mjs";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const semver =
  /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?(\+[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$/;

export const RELEASE_FILES = Object.freeze([
  "Cargo.toml",
  "Cargo.lock",
  "workers/superaligned-worker/Cargo.toml",
  "workers/superaligned-worker/Cargo.lock",
  SPEC,
  ...SDKS.flatMap((dir) => [`${dir}/contracts/openapi.json`, `${dir}/contracts/superaligned.json`]),
]);

export const isSemver = (v) => semver.test(v);

export function workspaceVersion(toml) {
  const normalized = toml.replace(/\r\n/g, "\n");
  const sec = normalized.match(/^\[workspace\.package\]\n((?:(?!\[).*\n?)*)/m);
  const m = sec?.[1].match(/^version = "([^"]+)"/m);
  if (!m) throw new Error("no [workspace.package] version in Cargo.toml");
  return m[1];
}

export function workerVersion(toml) {
  const normalized = toml.replace(/\r\n/g, "\n");
  const sec = normalized.match(/^\[package\]\n((?:(?!\[).*\n?)*)/m);
  const m = sec?.[1].match(/^version = "([^"]+)"/m);
  if (!m) throw new Error("no [package] version in workers/superaligned-worker/Cargo.toml");
  return m[1];
}

export function bump(toml, ver) {
  workspaceVersion(toml);
  return toml
    .replace(/^(\[workspace\.package\]\r?\n(?:(?!\[).*\r?\n)*?version = ")[^"]+(")/m, `$1${ver}$2`)
    .replace(/^([\w-]+ = \{ path = "crates\/[^"]+", version = ")[^"]+(")/gm, `$1${ver}$2`);
}

export function bumpWorker(toml, ver) {
  workerVersion(toml);
  return toml.replace(/^(\[package\]\r?\n(?:(?!\[).*\r?\n)*?version = ")[^"]+(")/m, `$1${ver}$2`);
}

export function checkTag(tag, workspaceVer, workerVer) {
  const errors = [];
  if (tag !== `v${workspaceVer}`) {
    errors.push(`tag ${tag} does not match workspace version ${workspaceVer} (expected v${workspaceVer})`);
  }
  if (tag !== `v${workerVer}`) {
    errors.push(
      `tag ${tag} does not match worker version ${workerVer} in workers/superaligned-worker/Cargo.toml (expected v${workerVer})`,
    );
  }
  return errors;
}

const run = (cmd, args) => execFileSync(cmd, args, { cwd: root, stdio: "inherit" });

function main(args) {
  const manifest = join(root, "Cargo.toml");
  const workerManifest = join(root, "workers/superaligned-worker/Cargo.toml");
  const cur = workspaceVersion(readFileSync(manifest, "utf8"));
  const workerCur = workerVersion(readFileSync(workerManifest, "utf8"));
  if (args[0] === "--current") {
    console.log(cur);
    return 0;
  }
  if (args[0] === "--check-tag") {
    const tag = args[1];
    const errors = checkTag(tag, cur, workerCur);
    if (errors.length === 0) return 0;
    for (const error of errors) console.error(error);
    return 1;
  }
  const ver = args[0];
  if (!ver || !isSemver(ver)) {
    console.error("usage: release-prepare.mjs <X.Y.Z> | --current | --check-tag <tag>");
    return 1;
  }
  if (ver === cur) {
    console.error(`workspace version is already ${cur}`);
    return 1;
  }
  const dirty = execFileSync("git", ["status", "--porcelain"], {
    cwd: root,
    encoding: "utf8",
  });
  if (dirty.trim()) {
    console.error("working tree is dirty");
    return 1;
  }
  writeFileSync(manifest, bump(readFileSync(manifest, "utf8"), ver));
  writeFileSync(workerManifest, bumpWorker(readFileSync(workerManifest, "utf8"), ver));
  run("cargo", ["update", "--workspace"]);
  run("cargo", ["update", "--manifest-path", workerManifest, "--workspace"]);
  const openapi = execFileSync("cargo", ["run", "-p", "superaligned-engine", "--example", "openapi"], {
    cwd: root,
    encoding: "utf8",
    stdio: ["ignore", "pipe", "inherit"],
  });
  writeFileSync(join(root, SPEC), openapi);
  run("node", ["scripts/sync-sdk-contracts.mjs"]);
  run("git", ["add", ...RELEASE_FILES]);
  run("git", ["commit", "-m", `chore(release): prepare ${ver}`]);
  return 0;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  process.exit(main(process.argv.slice(2)));
}
