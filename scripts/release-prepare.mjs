import { execFileSync } from "node:child_process";
import { readFileSync, writeFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const semver =
  /^(0|[1-9]\d*)\.(0|[1-9]\d*)\.(0|[1-9]\d*)(-[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?(\+[0-9A-Za-z-]+(\.[0-9A-Za-z-]+)*)?$/;

export const isSemver = (v) => semver.test(v);

export function workspaceVersion(toml) {
  const sec = toml.match(/^\[workspace\.package\]\n((?:(?!\[).*\n?)*)/m);
  const m = sec?.[1].match(/^version = "([^"]+)"/m);
  if (!m) throw new Error("no [workspace.package] version in Cargo.toml");
  return m[1];
}

export function bump(toml, ver) {
  workspaceVersion(toml);
  return toml
    .replace(/^(\[workspace\.package\]\n(?:(?!\[).*\n)*?version = ")[^"]+(")/m, `$1${ver}$2`)
    .replace(/^([\w-]+ = \{ path = "crates\/[^"]+", version = ")[^"]+(")/gm, `$1${ver}$2`);
}

const run = (cmd, args) => execFileSync(cmd, args, { cwd: root, stdio: "inherit" });

function main(args) {
  const manifest = join(root, "Cargo.toml");
  const cur = workspaceVersion(readFileSync(manifest, "utf8"));
  if (args[0] === "--current") {
    console.log(cur);
    return 0;
  }
  if (args[0] === "--check-tag") {
    const tag = args[1];
    if (tag === `v${cur}`) return 0;
    console.error(`tag ${tag} does not match workspace version ${cur} (expected v${cur})`);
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
  const workerManifest = join(root, "workers/bfm-worker/Cargo.toml");
  writeFileSync(
    workerManifest,
    readFileSync(workerManifest, "utf8").replace(/^(\[package\]\n(?:(?!\[).*\n)*?version = ")[^"]+(")/m, `$1${ver}$2`),
  );
  run("cargo", ["update", "--workspace"]);
  run("cargo", ["update", "--manifest-path", workerManifest, "--workspace"]);
  run("git", ["add", "Cargo.toml", "Cargo.lock", "workers/bfm-worker/Cargo.toml", "workers/bfm-worker/Cargo.lock"]);
  run("git", ["commit", "-m", `chore(release): prepare ${ver}`]);
  return 0;
}

if (process.argv[1] === fileURLToPath(import.meta.url)) {
  process.exit(main(process.argv.slice(2)));
}
