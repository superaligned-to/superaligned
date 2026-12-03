#!/usr/bin/env node

import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

export const MAX_RUNTIME_CRATES = 20;

export const MAX_LOCK_CRATES = 263;

export const MAX_BUILD_SCRIPT_CRATES = 43;

export const MAX_PROC_MACRO_CRATES = 21;

export const SHIPPED_CRATES = ["bfm-engine", "aclp-hooks", "superaligned-cli"];

export const PUBLISHABLE_CRATES = [];

export const TOOL_CRATES = ["bfm-tests"];

export const BUILD_SCRIPT_ALLOWLIST = {
  serde:
    "serde's cfg-probe build script; the `derive` feature is enabled deliberately and its proc macro is allowlisted separately.",
  serde_json: "the serde family's build script; JSON is the wire and frontmatter format.",
  rustls: "provider/feature detection for the TLS engine used by PostgreSQL DSNs and outbound HTTPS.",
  libc: "feature-detection script; reached through tokio.",
  ring: "the TLS crypto provider this workspace pins; its C/asm build is the reason aws-lc-rs (cmake toolchain) and native-tls (system OpenSSL) were rejected.",
};

export const PROC_MACRO_ALLOWLIST = {
  serde_derive: "arrives via serde's `derive` feature; the wire types would otherwise be hand-written.",
  "tokio-macros": "arrives via tokio's `macros` feature (`#[tokio::main]`, `select!`).",
};

const normalKind = (kind) => kind === null || kind === undefined || kind === "normal";

const isBuildScript = (pkg) => (pkg.targets ?? []).some((t) => (t.kind ?? []).includes("custom-build"));

const isProcMacro = (pkg) => (pkg.targets ?? []).some((t) => (t.kind ?? []).includes("proc-macro"));

const inheritsVersion = (text) => {
  const pkg = text.split(/^\[(?!package\])/m)[0] ?? "";
  return /^\s*version\.workspace\s*=\s*true\b/m.test(pkg) || /^\s*version\s*=\s*\{\s*workspace\s*=\s*true\b/m.test(pkg);
};

export function checkCrates({ metadata = {}, manifests = {} } = {}) {
  const errors = [];
  const packages = metadata.packages ?? [];
  const members = new Set(metadata.workspace_members ?? []);
  const memberNames = new Set([...SHIPPED_CRATES, ...TOOL_CRATES]);
  const workspaceNames = new Set(packages.filter((p) => members.has(p.id)).map((p) => p.name));
  const byId = new Map(packages.map((p) => [p.id, p]));
  const nodes = new Map((metadata.resolve?.nodes ?? []).map((n) => [n.id, n]));

  if (!metadata.resolve || !Array.isArray(metadata.resolve.nodes)) {
    errors.push("cargo metadata must include the locked resolve graph");
  }
  for (const name of memberNames) {
    const matches = packages.filter((pkg) => pkg.name === name && members.has(pkg.id));
    if (matches.length !== 1) errors.push(`required workspace crate ${name} must be present exactly once`);
  }
  for (const id of members) {
    if (!byId.has(id)) errors.push(`workspace member ${id} has no package metadata`);
    if (!nodes.has(id)) errors.push(`workspace member ${id} has no resolve node`);
  }
  for (const node of nodes.values()) {
    if (!byId.has(node.id)) errors.push(`resolve node ${node.id} has no package metadata`);
    for (const dep of node.deps ?? []) {
      if (!byId.has(dep.pkg)) errors.push(`resolved dependency ${dep.pkg} has no package metadata`);
      if (!nodes.has(dep.pkg)) errors.push(`resolved dependency ${dep.pkg} has no resolve node`);
      if (!Array.isArray(dep.dep_kinds) || dep.dep_kinds.length === 0) {
        errors.push(`resolved dependency ${dep.pkg} has no dependency kinds`);
      }
    }
  }
  for (const pkg of packages) {
    if (!SHIPPED_CRATES.includes(pkg.name) || !members.has(pkg.id)) continue;
    for (const dep of pkg.dependencies ?? []) {
      if (!normalKind(dep.kind) || dep.optional) continue;
      const resolved = (nodes.get(pkg.id)?.deps ?? []).some(
        (edge) => byId.get(edge.pkg)?.name === dep.name && (edge.dep_kinds ?? []).some((kind) => normalKind(kind.kind)),
      );
      if (!resolved) errors.push(`${pkg.name} runtime dependency ${dep.name} is missing from the resolve graph`);
    }
  }

  const publishable = new Set(PUBLISHABLE_CRATES);
  for (const pkg of packages) {
    if (!members.has(pkg.id)) continue;
    if (memberNames.has(pkg.name) && !publishable.has(pkg.name)) {
      if (!Array.isArray(pkg.publish) || pkg.publish.length > 0) {
        errors.push(`${pkg.name} is internal and must set publish = false`);
      }
    } else if (inheritsVersion(manifests[pkg.name] ?? "")) {
      errors.push(`${pkg.name} is publishable and must not inherit the workspace version`);
    }
  }

  const runtime = new Set();
  for (const pkg of packages) {
    if (!SHIPPED_CRATES.includes(pkg.name)) continue;
    for (const dep of pkg.dependencies ?? []) {
      if (normalKind(dep.kind) && !workspaceNames.has(dep.name)) runtime.add(dep.name);
    }
  }

  const closure = new Set();
  const queue = [];
  for (const pkg of packages) {
    if (SHIPPED_CRATES.includes(pkg.name)) {
      closure.add(pkg.id);
      queue.push(pkg.id);
    }
  }
  while (queue.length > 0) {
    const node = nodes.get(queue.pop());
    for (const dep of node?.deps ?? []) {
      if (!(dep.dep_kinds ?? []).some((k) => normalKind(k.kind))) continue;
      if (closure.has(dep.pkg)) continue;
      closure.add(dep.pkg);
      queue.push(dep.pkg);
    }
  }
  const external = [...closure].filter((id) => !members.has(id) && byId.has(id)).map((id) => byId.get(id));

  const carriers = external.filter(isBuildScript);
  const macros = external.filter(isProcMacro);

  for (const pkg of packages) {
    if (!SHIPPED_CRATES.includes(pkg.name)) continue;
    for (const dep of pkg.dependencies ?? []) {
      if (!normalKind(dep.kind) || workspaceNames.has(dep.name)) continue;
      const resolved = external.filter((c) => c.name === dep.name);
      if (resolved.some(isBuildScript) && !Object.hasOwn(BUILD_SCRIPT_ALLOWLIST, dep.name)) {
        errors.push(
          `${dep.name} ships a build.rs but is not in BUILD_SCRIPT_ALLOWLIST (add it with a reason, or drop it)`,
        );
      }
      if (resolved.some(isProcMacro) && !Object.hasOwn(PROC_MACRO_ALLOWLIST, dep.name)) {
        errors.push(
          `${dep.name} is a proc macro but is not in PROC_MACRO_ALLOWLIST (add it with a reason, or drop it)`,
        );
      }
    }
  }

  if (runtime.size > MAX_RUNTIME_CRATES) {
    errors.push(
      `${runtime.size} runtime crates exceed the ceiling of ${MAX_RUNTIME_CRATES}: ${[...runtime].sort().join(", ")}`,
    );
  }
  if (external.length > MAX_LOCK_CRATES) {
    errors.push(`${external.length} locked crates exceed the ceiling of ${MAX_LOCK_CRATES}`);
  }
  if (carriers.length > MAX_BUILD_SCRIPT_CRATES) {
    errors.push(
      `${carriers.length} build.rs crates exceed the budget of ${MAX_BUILD_SCRIPT_CRATES}: ${carriers
        .map((p) => p.name)
        .sort()
        .join(", ")}`,
    );
  }
  if (macros.length > MAX_PROC_MACRO_CRATES) {
    errors.push(
      `${macros.length} proc-macro crates exceed the budget of ${MAX_PROC_MACRO_CRATES}: ${macros
        .map((p) => p.name)
        .sort()
        .join(", ")}`,
    );
  }

  const tools = new Set();
  for (const pkg of packages) {
    const shipped = SHIPPED_CRATES.includes(pkg.name);
    const tool = TOOL_CRATES.includes(pkg.name);
    if (!shipped && !tool) continue;
    for (const dep of pkg.dependencies ?? []) {
      const kind = normalKind(dep.kind) ? "normal" : dep.kind;
      if (shipped && kind === "normal") continue;
      if (workspaceNames.has(dep.name)) continue;
      tools.add(`${kind}:${dep.name}`);
    }
  }

  return {
    ok: errors.length === 0,
    errors,
    counts: {
      runtime: runtime.size,
      lock: external.length,
      buildScripts: carriers.length,
      procMacros: macros.length,
      tools: tools.size,
    },
  };
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const root = join(dirname(fileURLToPath(import.meta.url)), "..");
  const res = spawnSync("cargo", ["metadata", "--format-version", "1", "--locked"], {
    cwd: root,
    encoding: "utf8",
    maxBuffer: 512 * 1024 * 1024,
  });
  if (res.status !== 0) {
    console.error(
      "check:crates  cargo metadata --locked failed (is Cargo.lock current? run `cargo metadata --format-version 1` and commit the result)",
    );
    process.stderr.write(res.stderr ?? "");
    process.exit(1);
  }
  const metadata = JSON.parse(res.stdout);
  const ids = new Set(metadata.workspace_members);
  const manifests = Object.fromEntries(
    metadata.packages.filter((p) => ids.has(p.id)).map((p) => [p.name, readFileSync(p.manifest_path, "utf8")]),
  );
  const { ok, errors, counts } = checkCrates({ metadata, manifests });
  if (!ok) {
    for (const e of errors) console.error(`check:crates  ${e}`);
    process.exit(1);
  }
  console.log(
    `check:crates  ok - ${counts.runtime}/${MAX_RUNTIME_CRATES} runtime, ${counts.lock}/${MAX_LOCK_CRATES} locked, ` +
      `${counts.buildScripts}/${MAX_BUILD_SCRIPT_CRATES} build scripts, ${counts.procMacros}/${MAX_PROC_MACRO_CRATES} proc macros ` +
      `(tools bucket: ${counts.tools})`,
  );
}
