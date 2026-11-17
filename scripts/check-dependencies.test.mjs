import assert from "node:assert/strict";
import test from "node:test";
import { checkDependencies, INSTALL_SCRIPT_ALLOWLIST, MAX_OPENCLAW_RUNTIME_DEPS } from "./check-dependencies.mjs";

function fixture() {
  const manifests = {
    "package.json": { name: "bfm", private: true, type: "module", devDependencies: { typescript: "1.0.0" } },
    "apps/openclaw/package.json": { name: "@superaligned/bfm-openclaw", private: true, type: "module" },
  };
  return {
    manifests,
    installedPackages: [{ name: "typescript", version: "1.0.0" }],
    onlyBuiltDependencies: ["esbuild"],
  };
}

test("GEN-EP-006 exports the zero-dependency plugin ceiling", () => {
  assert.equal(MAX_OPENCLAW_RUNTIME_DEPS, 0);
  assert.deepEqual(Object.keys(INSTALL_SCRIPT_ALLOWLIST), ["esbuild"]);
  assert.equal(checkDependencies(fixture()).ok, true);
});

test("Openclaw zero boundary passes; one runtime or optional dependency fails", () => {
  for (const field of ["dependencies", "optionalDependencies"]) {
    const input = fixture();
    input.manifests["apps/openclaw/package.json"][field] = { extra: "1" };
    assert.match(checkDependencies(input).errors.join("\n"), /1 runtime dependencies.*0/);
  }
});

test("all manifest identities and installed package inventory are required", () => {
  for (const path of Object.keys(fixture().manifests)) {
    for (const field of ["missing", "name", "type", "private"]) {
      const input = fixture();
      if (field === "missing") delete input.manifests[path];
      else input.manifests[path][field] = "wrong";
      assert.equal(checkDependencies(input).ok, false, `${path}: ${field}`);
    }
  }
  const input = fixture();
  input.installedPackages = [];
  assert.equal(checkDependencies(input).ok, false);
  input.installedPackages = undefined;
  assert.equal(checkDependencies(input).ok, false);
});

test("all install lifecycle phases fail on transitive dependencies", () => {
  for (const phase of ["preinstall", "install", "postinstall"]) {
    const input = fixture();
    input.installedPackages.push({ name: "transitive", version: "1", scripts: { [phase]: "node code.js" } });
    assert.match(checkDependencies(input).errors.join("\n"), /transitive.*lifecycle/);
  }
});

test("only the reasoned workspace lifecycle exception passes", () => {
  for (const [name, reason] of Object.entries(INSTALL_SCRIPT_ALLOWLIST)) {
    assert.ok(reason.length > 20);
    const input = fixture();
    input.installedPackages.push({ name, version: "1", scripts: { postinstall: "node setup.js" } });
    assert.equal(checkDependencies(input).ok, true, name);
  }
  for (const allowlist of [[], ["esbuild", "unexpected"]]) {
    const input = fixture();
    input.onlyBuiltDependencies = allowlist;
    assert.equal(checkDependencies(input).ok, false);
  }
});

test("missing required installed dependency cannot pass a nonempty inventory", () => {
  const input = fixture();
  input.installedPackages = [{ name: "other", version: "1.0.0" }];
  assert.match(checkDependencies(input).errors.join("\n"), /typescript.*absent from the installed graph/);
});

test("workspace manifests also refuse install lifecycle code", () => {
  const input = fixture();
  input.manifests["apps/openclaw/package.json"].scripts = { preinstall: "node local.js" };
  assert.match(checkDependencies(input).errors.join("\n"), /bfm-openclaw.*lifecycle/);
});
