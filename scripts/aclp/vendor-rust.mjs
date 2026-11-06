#!/usr/bin/env node
// Usage: node scripts/aclp/vendor-rust.mjs /absolute/path/to/pinned-sdk-checkout
// Archives tracked source at the exact pin; never modifies the checkout, runs
// package lifecycle code, or resolves a different dependency version.
import { execFileSync } from "node:child_process";
import { createHash } from "node:crypto";
import {
  copyFileSync,
  cpSync,
  existsSync,
  mkdirSync,
  mkdtempSync,
  readdirSync,
  readFileSync,
  rmSync,
  writeFileSync,
} from "node:fs";
import { tmpdir } from "node:os";
import { dirname, isAbsolute, join, relative, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const PIN = "1389f3f3681bf618a9b7b6f7bed571319cef96db";
const REPOSITORY = "https://github.com/superaligned-to/agent-context-lifecycle-protocol";
const PATCH_ID = "clean-eof-decoded-frame-drain-v1";
const CRATE = "crates/agent-context-lifecycle-protocol";
const here = dirname(fileURLToPath(import.meta.url));
const root = resolve(here, "../..");
const source = process.argv[2];
if (!source || !isAbsolute(source) || process.argv.length !== 3) {
  throw new Error("Usage: node scripts/aclp/vendor-rust.mjs /absolute/path/to/pinned-sdk-checkout");
}
const patchFile = join(here, "clean-eof-drain.patch");
const patch = readFileSync(patchFile);
for (const match of patch.toString("utf8").matchAll(/^\+\+\+ b\/(.+)$/gm)) {
  if (!/^src\/(?:server|stdio)\/[a-z_]+\.rs$/.test(match[1])) {
    throw new Error(`Rust SDK patch changes an unexpected path: ${match[1]}`);
  }
}
const temporary = mkdtempSync(join(tmpdir(), "memory-aclp-rust-vendor-"));
try {
  const archive = execFileSync(
    "git",
    [
      "archive",
      "--format=tar",
      PIN,
      "Cargo.toml",
      `${CRATE}/Cargo.toml`,
      `${CRATE}/src`,
      `${CRATE}/LICENSE`,
      `${CRATE}/README.md`,
    ],
    {
      cwd: source,
      maxBuffer: 16 * 1024 * 1024,
    },
  );
  execFileSync("tar", ["-xf", "-", "-C", temporary], { input: archive });
  const upstream = join(temporary, CRATE);
  const generated = join(temporary, "generated");
  mkdirSync(generated);
  cpSync(join(upstream, "src"), join(generated, "src"), { recursive: true });
  for (const name of ["LICENSE", "README.md"]) copyFileSync(join(upstream, name), join(generated, name));
  let manifest = readFileSync(join(upstream, "Cargo.toml"), "utf8");
  const materialize = (before, after) => {
    const line = `\n${before}\n`;
    if (manifest.split(line).length !== 2) throw new Error(`Pinned Rust manifest changed: ${before}`);
    manifest = manifest.replace(line, `\n${after}\n`);
  };
  for (const [key, value] of Object.entries({
    version: "0.1.0",
    edition: "2024",
    license: "MIT",
    repository: REPOSITORY,
    homepage: REPOSITORY,
    "rust-version": "1.93",
  })) {
    materialize(`${key}.workspace = true`, `${key} = ${JSON.stringify(value)}`);
  }
  materialize(
    'categories = ["network-programming", "encoding", "api-bindings"]',
    'categories = ["network-programming", "encoding", "api-bindings"]\npublish = false',
  );
  materialize(
    'include = ["src/**/*.rs", "Cargo.toml", "README.md", "LICENSE"]',
    'include = ["src/**/*.rs", "Cargo.toml", "README.md", "LICENSE", "memory-provenance.json"]',
  );
  materialize("serde.workspace = true", 'serde = { version = "1.0.229", features = ["derive"] }');
  materialize("serde_json.workspace = true", 'serde_json = { version = "1.0.154", features = ["unbounded_depth"] }');
  materialize("thiserror.workspace = true", 'thiserror = "2.0.21"');
  materialize("url.workspace = true", 'url = "2.5.8"');
  const tokioWorkspace = "tokio = { workspace = true,";
  if (manifest.split(tokioWorkspace).length !== 3) throw new Error("Pinned Rust Tokio requirements changed");
  manifest = manifest.replaceAll(tokioWorkspace, 'tokio = { version = "1.53.3", default-features = false,');
  writeFileSync(join(generated, "Cargo.toml"), manifest);
  execFileSync("git", ["apply", "--whitespace=error", patchFile], { cwd: generated, stdio: "inherit" });
  const files = {};
  const inventory = (directory) => {
    for (const entry of readdirSync(directory, { withFileTypes: true }).sort((a, b) =>
      a.name.localeCompare(b.name, "en"),
    )) {
      const path = join(directory, entry.name);
      if (entry.isDirectory()) inventory(path);
      else if (entry.isFile())
        files[relative(generated, path).split("\\").join("/")] = createHash("sha256")
          .update(readFileSync(path))
          .digest("hex");
      else throw new Error("Unexpected non-file in Rust SDK source archive");
    }
  };
  inventory(generated);
  writeFileSync(
    join(generated, "memory-provenance.json"),
    `${JSON.stringify(
      {
        repository: REPOSITORY,
        revision: PIN,
        crate: CRATE,
        patch: {
          id: PATCH_ID,
          path: "scripts/aclp/clean-eof-drain.patch",
          sha256: createHash("sha256").update(patch).digest("hex"),
        },
        generator: "node scripts/aclp/vendor-rust.mjs /absolute/path/to/pinned-sdk-checkout",
        manifest:
          "Upstream workspace metadata/dependencies materialized unchanged; publish disabled; provenance included.",
        files,
      },
      null,
      2,
    )}\n`,
  );
  const destination = join(root, "vendor/aclp-rust");
  if (existsSync(destination) && !existsSync(join(destination, "memory-provenance.json"))) {
    throw new Error("Refusing to replace an unrecognized Rust SDK vendor directory");
  }
  rmSync(destination, { recursive: true, force: true });
  cpSync(generated, destination, { recursive: true });
  const bytes = Object.keys(files).reduce((sum, path) => sum + readFileSync(join(generated, path)).length, 0);
  console.log(
    JSON.stringify({
      generated: "vendor/aclp-rust",
      revision: PIN,
      patch: PATCH_ID,
      files: Object.keys(files).length,
      bytes,
    }),
  );
} finally {
  rmSync(temporary, { recursive: true, force: true });
}
