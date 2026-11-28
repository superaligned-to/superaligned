import assert from "node:assert/strict";
import test from "node:test";
import {
  BUILD_SCRIPT_ALLOWLIST,
  checkCrates,
  MAX_BUILD_SCRIPT_CRATES,
  MAX_LOCK_CRATES,
  MAX_PROC_MACRO_CRATES,
  MAX_RUNTIME_CRATES,
  PROC_MACRO_ALLOWLIST,
  PUBLISHABLE_CRATES,
  SHIPPED_CRATES,
  TOOL_CRATES,
} from "./check-crates.mjs";

const publishable = new Set(PUBLISHABLE_CRATES);

function graph(count = 0, { direct = count, target } = {}) {
  const packages = [...SHIPPED_CRATES, ...TOOL_CRATES].map((name) => ({
    id: name,
    name,
    dependencies: [],
    targets: [],
    publish: publishable.has(name) ? null : [],
  }));
  const workspace_members = packages.map((pkg) => pkg.id);
  const nodes = packages.map((pkg) => ({ id: pkg.id, deps: [] }));
  for (let index = 0; index < count; index++) {
    const name = `external-${index}`;
    packages.push({ id: name, name, dependencies: [], targets: target ? [{ kind: [target] }] : [] });
    nodes.push({ id: name, deps: [] });
    if (index < direct) {
      packages[0].dependencies.push({ name, kind: null });
      nodes[0].deps.push({ name, pkg: name, dep_kinds: [{ kind: null }] });
    } else {
      nodes.at(-2).deps.push({ name, pkg: name, dep_kinds: [{ kind: null }] });
    }
  }
  return { packages, workspace_members, resolve: { nodes } };
}
const result = (metadata) => checkCrates({ metadata });

test("GEN-EP-006 preserves every documented Rust ceiling", () => {
  assert.equal(MAX_RUNTIME_CRATES, 22);
  assert.equal(MAX_LOCK_CRATES, 279);
  assert.equal(MAX_BUILD_SCRIPT_CRATES, 48);
  assert.equal(MAX_PROC_MACRO_CRATES, 23);
});

test("complete shipped and tools workspace passes; empty metadata does not", () => {
  assert.equal(result(graph()).ok, true);
  assert.equal(result({}).ok, false);
});

for (const name of [...SHIPPED_CRATES, ...TOOL_CRATES]) {
  test(`requires workspace package and resolve node for ${name}`, () => {
    const missingPackage = graph();
    missingPackage.packages = missingPackage.packages.filter((pkg) => pkg.name !== name);
    assert.equal(result(missingPackage).ok, false);
    const missingMember = graph();
    missingMember.workspace_members = missingMember.workspace_members.filter((id) => id !== name);
    assert.equal(result(missingMember).ok, false);
    const missingNode = graph();
    missingNode.resolve.nodes = missingNode.resolve.nodes.filter((node) => node.id !== name);
    assert.equal(result(missingNode).ok, false);
  });
}

test("requires a complete resolved graph and direct dependency resolution", () => {
  const metadata = graph(1);
  metadata.resolve = null;
  assert.equal(result(metadata).ok, false);
  for (const omission of ["node", "package", "edge"]) {
    const broken = graph(1);
    if (omission === "node") broken.resolve.nodes.pop();
    if (omission === "package") broken.packages.pop();
    if (omission === "edge") broken.resolve.nodes[0].deps = [];
    assert.equal(result(broken).ok, false, omission);
  }
});

test("runtime boundary passes and one over fails", () => {
  assert.equal(result(graph(MAX_RUNTIME_CRATES)).ok, true);
  assert.match(result(graph(MAX_RUNTIME_CRATES + 1)).errors.join("\n"), /runtime crates exceed/);
});

test("normal locked closure boundary passes and one over fails", () => {
  assert.equal(result(graph(MAX_LOCK_CRATES, { direct: 1 })).ok, true);
  assert.match(result(graph(MAX_LOCK_CRATES + 1, { direct: 1 })).errors.join("\n"), /locked crates exceed/);
});

for (const [target, ceiling, diagnostic] of [
  ["custom-build", MAX_BUILD_SCRIPT_CRATES, /build.rs crates exceed/],
  ["proc-macro", MAX_PROC_MACRO_CRATES, /proc-macro crates exceed/],
]) {
  test(`${target} transitive ceiling passes and one over fails`, () => {
    const at = graph(ceiling + 1, { direct: 1, target });
    at.packages[SHIPPED_CRATES.length + TOOL_CRATES.length].targets = [];
    assert.equal(result(at).ok, true);
    const over = graph(ceiling + 2, { direct: 1, target });
    over.packages[SHIPPED_CRATES.length + TOOL_CRATES.length].targets = [];
    assert.match(result(over).errors.join("\n"), diagnostic);
  });
}

for (const [target, allowlist] of [
  ["custom-build", BUILD_SCRIPT_ALLOWLIST],
  ["proc-macro", PROC_MACRO_ALLOWLIST],
]) {
  test(`${target} direct lifecycle requires a reasoned allowlist entry`, () => {
    assert.equal(result(graph(1, { target })).ok, false);
    for (const [name, reason] of Object.entries(allowlist)) {
      assert.ok(reason.trim().length > 20);
      const metadata = graph(1, { target });
      metadata.packages.at(-1).name = name;
      metadata.packages[0].dependencies[0].name = name;
      metadata.resolve.nodes[0].deps[0].name = name.replaceAll("-", "_");
      assert.equal(result(metadata).ok, true, name);
    }
  });
}

test("dev and build edges stay in the separate tools bucket", () => {
  const metadata = graph(2);
  metadata.packages[0].dependencies.forEach((dep, index) => {
    dep.kind = index ? "build" : "dev";
  });
  metadata.resolve.nodes[0].deps.forEach((dep, index) => {
    dep.dep_kinds[0].kind = index ? "build" : "dev";
  });
  const checked = result(metadata);
  assert.equal(checked.ok, true);
  assert.deepEqual(checked.counts, { runtime: 0, lock: 0, buildScripts: 0, procMacros: 0, tools: 2 });
});

test("unpublished tool runtime dependencies never consume shipped ceilings", () => {
  const metadata = graph(MAX_RUNTIME_CRATES + 1);
  const toolIndex = SHIPPED_CRATES.length;
  metadata.packages[toolIndex].dependencies = metadata.packages[0].dependencies;
  metadata.packages[0].dependencies = [];
  metadata.resolve.nodes[toolIndex].deps = metadata.resolve.nodes[0].deps;
  metadata.resolve.nodes[0].deps = [];
  const checked = result(metadata);
  assert.equal(checked.ok, true);
  assert.equal(checked.counts.runtime, 0);
  assert.equal(checked.counts.lock, 0);
  assert.equal(checked.counts.tools, MAX_RUNTIME_CRATES + 1);
});

function withLib(manifest) {
  const metadata = graph();
  metadata.packages.push({ id: "bfm-x", name: "bfm-x", dependencies: [], targets: [], publish: null });
  metadata.workspace_members.push("bfm-x");
  metadata.resolve.nodes.push({ id: "bfm-x", deps: [] });
  return checkCrates({ metadata, manifests: { "bfm-x": manifest } });
}

test("an internal crate without publish = false fails", () => {
  const metadata = graph();
  const internal = metadata.packages.find((pkg) => !publishable.has(pkg.name));
  internal.publish = null;
  assert.match(
    result(metadata).errors.join("\n"),
    new RegExp(`${internal.name} is internal and must set publish = false`),
  );
});

test("a publishable member must not inherit the workspace version", () => {
  const msg = /bfm-x is publishable and must not inherit the workspace version/;
  assert.match(withLib('[package]\nname = "bfm-x"\nversion.workspace = true\n').errors.join("\n"), msg);
  assert.match(withLib('[package]\nname = "bfm-x"\nversion = { workspace = true }\n').errors.join("\n"), msg);
  assert.equal(withLib('[package]\nname = "bfm-x"\nversion = "0.1.0"\n').ok, true);
});

test("a shipped crate depending on a workspace member keeps the runtime count", () => {
  const metadata = graph();
  metadata.packages.push({ id: "bfm-x", name: "bfm-x", dependencies: [], targets: [], publish: null });
  metadata.workspace_members.push("bfm-x");
  metadata.resolve.nodes.push({ id: "bfm-x", deps: [] });
  metadata.packages[0].dependencies.push({ name: "bfm-x", kind: null });
  metadata.resolve.nodes[0].deps.push({ name: "bfm-x", pkg: "bfm-x", dep_kinds: [{ kind: null }] });
  const checked = checkCrates({ metadata, manifests: { "bfm-x": '[package]\nversion = "0.1.0"\n' } });
  assert.equal(checked.ok, true);
  assert.equal(checked.counts.runtime, 0);
});
