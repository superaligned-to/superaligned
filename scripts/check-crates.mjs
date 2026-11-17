#!/usr/bin/env node
/**
 * The Rust supply-chain ceiling.
 *
 * The counting rule is stated rather than implied, because "a dependency" can
 * be read permissively and the ceiling would stop being enforced:
 *
 *   - `MAX_RUNTIME_CRATES` counts every entry in `[dependencies]` of the five
 *     shipped workspace crates (bfm-core|store|service|server|cli),
 *     deduplicated across the workspace and restricted to external packages
 *     (workspace members never count).
 *   - `MAX_LOCK_CRATES` counts every external package reachable from a shipped
 *     crate along normal dependency edges of the locked resolve graph. The
 *     lockfile is target-independent, so platform-only shims (windows_*,
 *     wasm, jni) are counted here; cargo-deny checks the three shipping
 *     targets separately (deny.toml, `[graph] targets`).
 *   - dev-dependencies and build-dependencies of shipped crates, and every
 *     dependency of the unpublished tool crate
 *     (bfm-tests), are counted in a separate "tools" bucket that neither
 *     ceiling covers — they are reported so growth is visible, not silent.
 *   - `BUILD_SCRIPT_ALLOWLIST` / `PROC_MACRO_ALLOWLIST` are the
 *     install-time-code analogue of the npm lifecycle-script refusal:
 *     a shipped crate may depend directly on a crate that ships
 *     a `build.rs` or a proc macro only when the name appears here with a
 *     reason. Transitive occurrences are allowed but counted against
 *     `MAX_BUILD_SCRIPT_CRATES` / `MAX_PROC_MACRO_CRATES`. Our own crates ship
 *     no `build.rs`.
 *
 * Every constant below is the first measurement (2026-10-16, toolchain
 * 1.98.0); a raise is made here, in writing, with what
 * forced it and what was rejected. Nothing is raised to match a bigger tree.
 *
 * Boundary tests: scripts/check-crates.test.mjs (GEN-EP-004 through GEN-EP-008).
 */

import { spawnSync } from "node:child_process";
import { readFileSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

// External crates, one per declared dependency across the shipped crates
// (deduplicated).
//
// Lowered from 29 to 25 (2026-11-06): removing client and server
// authentication orphaned `ring` (Google id_token verification) and `hmac`
// (refresh-token rotation); `p256` and `subtle` had no remaining caller.
// Lowered to 23 (2026-11-07): `cron` and `chrono-tz` lost their last caller.
// The ceiling sits at the measured count, so any new crate is a written raise.
//
// Two earlier raises still stand. The `aclp` crate (superaligned-to/aclp-rs)
// replaces hand-written ACLP protocol code, so the wire types and callback
// server follow the spec and the TypeScript SDK. `rusqlite`
// with `bundled` gives a single-file, zero-daemon store; SQLite is compiled
// from the vendored amalgamation by `libsqlite3-sys`'s build script, so the
// static musl release needs no system library. Rejected: `sqlx` (async, ~40
// crates and proc macros), `sqlite-vec` (registration needs `unsafe`, which
// the workspace forbids) and `postgresql_embedded`. No `cache` feature, so
// `hashlink`/`hashbrown`/`foldhash` stay out.
// Raised to 24 (2026-11-09): `toml_edit` for `bfm.toml` and profiles.
// Rejected: a hand-written reader, and staying on JSON (no comments).
// Lowered to 23 (2026-11-11): the Redis cache and its client are gone.
// Unchanged by `bfm-reldate` (2026-11-15): it is a workspace member, so it never
// counts, and its only dependency, `chrono`, was already counted.
// Unchanged by `bfm-beam` (2026-11-15): a workspace member with no dependencies.
// Unchanged by `bfm-scrub` (2026-11-15): an internal workspace member with no dependencies.
// Unchanged by `bfm-ctxpack` (2026-11-15): a workspace member with no dependencies.
// Raised to 24 (2026-11-15): `regex` replaces the hand-written operator-pattern
// matcher (`pattern.rs`, ~1000 lines of ECMAScript-flavoured parsing). It is
// already in the lock via `jsonschema`, so the lock, build-script and
// proc-macro ceilings do not move. Rejected: `regex-lite` (a second lock
// package, ASCII-only `\w`/`\b`/case folding).
export const MAX_RUNTIME_CRATES = 23;

// First measurement: 262 external packages in the normal-edge closure of the
// five shipped crates. A ceiling on direct deps alone would let the
// transitive graph grow unseen, which is the risk this number covers.
//
// Raised to 263 (2026-10-16): enabling `redis`'s `aio` + `tokio-comp` +
// `tokio-rustls-comp` features (the async cache arm and `rediss://` support,
// pinned in the root `Cargo.toml`) brings `async-lock` and `event-listener*`
// — and event-listener-strategy/parking with them — into the closure.
// Dropping redis's default features removed `num-bigint`, `num-integer` and
// `sha1_smol` in the same lock change, so the net is +1. The node:async_hooks
// equivalent (in-process async locking) is what the crate buys; a hand-rolled
// cache client over a raw socket was rejected.
//
// Raised to 266 (2026-10-21): the ACLP crate plus `thiserror` 2.x and
// `thiserror-impl` 2.x, which it uses while the workspace is still on 1.x.
//
// Raised to 270 (2026-10-21): `rusqlite`, `libsqlite3-sys`,
// `fallible-iterator` and `fallible-streaming-iterator` (the SQLite driver;
// see MAX_RUNTIME_CRATES). `pkg-config`/`vcpkg` are build edges.
//
// Raised to 298 (2026-11-06): `aclp`, the HTTP ACLP SDK the daemon's callback
// server uses. Its 28 new packages are almost all
// `jsonschema` (Draft-07 validation of every event against the pinned protocol
// schema, the same contract aclp-ts enforces with ajv): `fancy-regex`/`regex`
// for `pattern`, the `num-*` family for exact `multipleOf`, `fluent-uri`,
// `email_address` and `referencing` for formats and local `$ref`, plus
// `indexmap` for serde_json's preserved member order. Rejected: hand-written
// validation (drifts from the pinned schema and the TypeScript SDK) and
// staying on the retired stdio ACLP 0.1. Ratchet down when the vendored 0.1
// crate is deleted.
// Lowered to 286 (2026-11-07): `cron` and `chrono-tz` and their closure are gone.
// Raised to 291 (2026-11-09): `toml_edit` and its closure.
// Lowered to 283 (2026-11-11): the Redis client and its closure are gone.
export const MAX_LOCK_CRATES = 283;

// First measurement: 42 packages in the closure ship a `build.rs`. The count
// includes platform shims the lock resolves but our three shipping targets
// never build (that is what "target-independent lockfile" means); the budget
// is the tripwire for the graph growing without a review.
// Raised to 43 (2026-10-21): `thiserror` 2.x, via the ACLP crate.
// Raised to 44 (2026-10-21): `libsqlite3-sys`, which compiles the bundled
// SQLite amalgamation; `rusqlite` itself ships no build script.
// Raised to 50 (2026-11-06): `ahash`, `getrandom` 0.3, `jsonschema-value`,
// `ref-cast`, `unicode-general-category` and `zerocopy`, all via `aclp`'s
// `jsonschema` (see MAX_LOCK_CRATES).
// Lowered to 49 (2026-11-07) when `cron` and `chrono-tz` went.
export const MAX_BUILD_SCRIPT_CRATES = 49;

// First measurement: 18 packages in the closure ship proc macros (`syn`,
// `proc-macro2` and friends are their build-time closure).
// Raised to 19 (2026-10-21): `thiserror-impl` 2.x, via the ACLP crate.
// Raised to 24 (2026-11-06): `ref-cast-impl`, `strum_macros` and
// `zerocopy-derive` via `jsonschema`, `futures-macro` via `tokio-util`'s task
// tracking and `tracing-attributes` via `tracing`, all through `aclp`.
// Lowered to 23 (2026-11-07) when `cron` and `chrono-tz` went.
export const MAX_PROC_MACRO_CRATES = 23;

export const SHIPPED_CRATES = ["bfm-core", "bfm-store", "bfm-service", "bfm-server", "bfm-cli", "bfm-scrub"];

export const TOOL_CRATES = ["bfm-tests"];

// Direct dependencies of a shipped crate that ship a `build.rs`, with the
// reason each one is accepted.
export const BUILD_SCRIPT_ALLOWLIST = {
  serde:
    "serde's cfg-probe build script; the `derive` feature is enabled deliberately and its proc macro is allowlisted separately.",
  serde_json: "the serde family's build script; JSON is the wire and frontmatter format.",
  rustls: "provider/feature detection for the TLS engine used by PostgreSQL DSNs and outbound HTTPS.",
  getrandom: "OS-backend detection for `OsRng`; the full `rand` suite was rejected as unneeded.",
  libc: "feature-detection script; reached through tokio and rusqlite.",
  ring: "the TLS crypto provider this workspace pins; its C/asm build is the reason aws-lc-rs (cmake toolchain) and native-tls (system OpenSSL) were rejected.",
};

// Direct dependencies of a shipped crate that are proc macros (or, like
// serde_derive, arrive through a feature this workspace enables), with the
// reason each one is accepted. Same shape, same rule.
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

/**
 * Pure checker: takes parsed `cargo metadata --format-version 1 --locked` and
 * `manifests`, the raw Cargo.toml text of each workspace member by name.
 */
export function checkCrates({ metadata = {}, manifests = {} } = {}) {
  const errors = [];
  const packages = metadata.packages ?? [];
  const members = new Set(metadata.workspace_members ?? []);
  const memberNames = new Set([...SHIPPED_CRATES, ...TOOL_CRATES]);
  const workspaceNames = new Set(packages.filter((p) => members.has(p.id)).map((p) => p.name));
  const byId = new Map(packages.map((p) => [p.id, p]));
  const nodes = new Map((metadata.resolve?.nodes ?? []).map((n) => [n.id, n]));

  // Positive half: missing workspace roots or an unresolved graph must never
  // turn an empty dependency count into a green supply-chain report.
  if (!metadata.resolve || !Array.isArray(metadata.resolve.nodes)) {
    errors.push("cargo metadata must include the locked resolve graph (GEN-EP-005)");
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

  // Internal crates are never published; every other member is a publishable
  // package and versions on its own, so it must not inherit the product version.
  for (const pkg of packages) {
    if (!members.has(pkg.id)) continue;
    if (memberNames.has(pkg.name)) {
      if (!Array.isArray(pkg.publish) || pkg.publish.length > 0) {
        errors.push(`${pkg.name} is internal and must set publish = false`);
      }
    } else if (inheritsVersion(manifests[pkg.name] ?? "")) {
      errors.push(`${pkg.name} is publishable and must not inherit the workspace version`);
    }
  }

  // 1. Direct runtime dependencies of the shipped crates.
  const runtime = new Set();
  for (const pkg of packages) {
    if (!SHIPPED_CRATES.includes(pkg.name)) continue;
    for (const dep of pkg.dependencies ?? []) {
      if (normalKind(dep.kind) && !workspaceNames.has(dep.name)) runtime.add(dep.name);
    }
  }

  // 2. The normal-edge closure of the shipped crates (external packages only).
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

  // 3. A build.rs- or proc-macro-bearing *direct* dependency must be
  //    allowlisted by name (the install-time-code refusal).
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

  // 4. The ceilings themselves.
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

  // 5. The separately-counted buckets: dev/build deps of shipped crates and
  //    everything the unpublished tool crates use.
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
