import assert from "node:assert/strict";
import { createHash } from "node:crypto";
import { dirname, join } from "node:path";
import test from "node:test";
import { fileURLToPath } from "node:url";
import {
  checkDependencies,
  checkVendorProvenance,
  INSTALL_SCRIPT_ALLOWLIST,
  MAX_OPENCLAW_RUNTIME_DEPS,
  MAX_RUNTIME_DEPS,
  REQUIRED_UI_DEPENDENCIES,
  readVendorInputs,
  VENDOR_PROVENANCE_SHA256,
} from "./check-dependencies.mjs";

const root = join(dirname(fileURLToPath(import.meta.url)), "..");
const vendor = readVendorInputs(root);
const hash = (value) => createHash("sha256").update(value).digest("hex");
function fixture() {
  const manifests = {
    "package.json": { name: "memory", private: true, type: "module" },
    "apps/ui/package.json": {
      name: "memory-ui",
      private: true,
      type: "module",
      dependencies: Object.fromEntries(REQUIRED_UI_DEPENDENCIES.map((name) => [name, "1.0.0"])),
      devDependencies: { "@tanstack/router-plugin": "1.0.0" },
    },
    "apps/openclaw/package.json": { name: "@superaligned-to/memory-openclaw", private: true, type: "module" },
  };
  const names = new Set(
    Object.values(manifests).flatMap((manifest) =>
      Object.keys({ ...manifest.dependencies, ...manifest.devDependencies, ...manifest.peerDependencies }),
    ),
  );
  const workspaceNames = new Set(Object.values(manifests).map((manifest) => manifest.name));
  const installedPackages = [...names]
    .filter((name) => !workspaceNames.has(name))
    .map((name) => ({ name, version: "1.0.0" }));
  return { manifests, installedPackages, onlyBuiltDependencies: ["@tailwindcss/oxide", "esbuild"], vendor };
}

test("GEN-EP-006 exports the nine architectural dependencies and zero-dependency plugin ceilings", () => {
  assert.equal(MAX_RUNTIME_DEPS, 9);
  assert.equal(MAX_OPENCLAW_RUNTIME_DEPS, 0);
  assert.equal(REQUIRED_UI_DEPENDENCIES.length, 9);
  assert.equal(new Set(REQUIRED_UI_DEPENDENCIES).size, 9);
  assert.deepEqual(Object.keys(INSTALL_SCRIPT_ALLOWLIST).sort(), ["@tailwindcss/oxide", "esbuild"]);
  assert.deepEqual(VENDOR_PROVENANCE_SHA256, {
    aclpRust: "4ccbc96f7b0e685d2cafa1be9567871ee90798a7ae364fe0e58d4b039eb9a809",
  });
});

test("nine required dependencies pass, ten fail", () => {
  const input = fixture();
  assert.equal(checkDependencies(input).ok, true);
  input.manifests["apps/ui/package.json"].dependencies.extra = "1.0.0";
  input.installedPackages.push({ name: "extra", version: "1.0.0" });
  assert.match(checkDependencies(input).errors.join("\n"), /10 runtime dependencies.*9/);
});

test("Openclaw zero boundary passes; one runtime or optional dependency fails", () => {
  for (const field of ["dependencies", "optionalDependencies"]) {
    const input = fixture();
    input.manifests["apps/openclaw/package.json"][field] = { extra: "1" };
    assert.match(checkDependencies(input).errors.join("\n"), /1 runtime dependencies.*0/);
  }
});

test("every required dependency must be present with a nonempty specifier", () => {
  for (const name of REQUIRED_UI_DEPENDENCIES) {
    for (const value of [undefined, "", null, {}]) {
      const input = fixture();
      if (value === undefined) delete input.manifests["apps/ui/package.json"].dependencies[name];
      else input.manifests["apps/ui/package.json"].dependencies[name] = value;
      assert.equal(checkDependencies(input).ok, false, `${name}: ${value}`);
    }
  }
});

test("router plugin stays development-only", () => {
  const noPlugin = fixture();
  delete noPlugin.manifests["apps/ui/package.json"].devDependencies["@tanstack/router-plugin"];
  assert.equal(checkDependencies(noPlugin).ok, false);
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

test("only the two reasoned workspace lifecycle exceptions pass", () => {
  for (const [name, reason] of Object.entries(INSTALL_SCRIPT_ALLOWLIST)) {
    assert.ok(reason.length > 20);
    const input = fixture();
    input.installedPackages.push({ name, version: "1", scripts: { postinstall: "node setup.js" } });
    assert.equal(checkDependencies(input).ok, true, name);
  }
  for (const allowlist of [[], ["esbuild"], ["esbuild", "@tailwindcss/oxide", "unexpected"]]) {
    const input = fixture();
    input.onlyBuiltDependencies = allowlist;
    assert.equal(checkDependencies(input).ok, false);
  }
});

test("immutable vendor snapshots and every declared file pass", () => {
  assert.equal(checkVendorProvenance(vendor).ok, true);
});

test("aclpRust rejects missing provenance, source additions, omissions, changes and baseline rewriting", () => {
  for (const failure of ["provenance", "extra", "missing", "changed", "baseline"]) {
    const input = structuredClone(vendor);
    const snapshot = input.aclpRust;
    const path = Object.keys(snapshot.files).find((file) => file.startsWith("src/"));
    if (failure === "provenance") snapshot.provenance = undefined;
    if (failure === "extra") snapshot.files["src/unrecorded.ts"] = "extra";
    if (failure === "missing") delete snapshot.files[path];
    if (failure === "changed") snapshot.files[path] = Buffer.from("changed");
    if (failure === "baseline") {
      const manifest = JSON.parse(snapshot.provenance);
      manifest.files[path] = hash("changed");
      snapshot.provenance = JSON.stringify(manifest);
      snapshot.files[path] = Buffer.from("changed");
    }
    assert.equal(checkVendorProvenance(input).ok, false, failure);
  }
});

test("ACLP patch bytes are immutable", () => {
  const patch = structuredClone(vendor);
  patch.aclpRust.patch = Buffer.from("changed patch");
  assert.equal(checkVendorProvenance(patch).ok, false);
  delete patch.aclpRust.patch;
  assert.equal(checkVendorProvenance(patch).ok, false);
});

test("missing required installed dependency cannot pass a nonempty inventory", () => {
  const input = fixture();
  input.installedPackages = input.installedPackages.filter((pkg) => pkg.name !== "effect");
  assert.match(checkDependencies(input).errors.join("\n"), /effect.*absent from the installed graph/);
});

test("workspace manifests also refuse install lifecycle code", () => {
  const input = fixture();
  input.manifests["apps/ui/package.json"].scripts = { preinstall: "node local.js" };
  assert.match(checkDependencies(input).errors.join("\n"), /memory-ui.*lifecycle/);
});

test("malformed provenance fails closed rather than throwing", () => {
  for (const provenance of ["not json", "null", "{}", "[]"]) {
    const input = structuredClone(vendor);
    input.aclpRust.provenance = provenance;
    assert.equal(checkVendorProvenance(input).ok, false);
  }
});
