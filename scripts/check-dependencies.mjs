#!/usr/bin/env node
import { existsSync, readdirSync, readFileSync, realpathSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";

// GEN-EP-006/008: count every distinct dependencies/optionalDependencies name,
// including workspace source packages. Nine is the architecture, not a budget
// for bespoke substitutes: Geist typography, React + DOM, Effect typed
// effects, XState + React actors, and TanStack query/form/router.
// Router generation is development-only. Retaining these established engines
// avoids custom async orchestration, state machines, caching, forms or routing.
export const MAX_RUNTIME_DEPS = 9;
// Openclaw ships a self-contained bundle; no install-time runtime packages.
export const MAX_OPENCLAW_RUNTIME_DEPS = 0;
export const REQUIRED_UI_DEPENDENCIES = Object.freeze([
  "@fontsource-variable/geist",
  "react",
  "react-dom",
  "effect",
  "xstate",
  "@xstate/react",
  "@tanstack/react-query",
  "@tanstack/react-form",
  "@tanstack/react-router",
]);
export const INSTALL_SCRIPT_ALLOWLIST = Object.freeze({
  "@tailwindcss/oxide":
    "Native Tailwind CSS scanner setup; the workspace explicitly permits this upstream binary installer.",
  esbuild: "Vite's esbuild binary setup; the workspace explicitly permits the platform binary installer.",
});
const MANIFEST_IDENTITIES = Object.freeze({
  "package.json": "memory",
  "apps/ui/package.json": "memory-ui",
  "apps/openclaw/package.json": "@superaligned-to/memory-openclaw",
});
const LIFECYCLE = ["preinstall", "install", "postinstall"];
const object = (value) => value !== null && typeof value === "object" && !Array.isArray(value);
const specifier = (value) => typeof value === "string" && value.trim() !== "";
const runtimeNames = (manifest) => Object.keys({ ...manifest.dependencies, ...manifest.optionalDependencies });

/** Pure dependency checker; installedPackages includes every installed version,
 * not just direct dependencies.
 * Missing required manifests/dependencies/inventory fails the positive half.
 */
export function checkDependencies({ manifests = {}, installedPackages, onlyBuiltDependencies } = {}) {
  const errors = [];
  for (const [path, name] of Object.entries(MANIFEST_IDENTITIES)) {
    const manifest = manifests[path];
    if (!object(manifest)) {
      errors.push(`required manifest ${path} is missing`);
      continue;
    }
    if (manifest.name !== name || manifest.private !== true || manifest.type !== "module") {
      errors.push(`${path} must retain package identity ${name}, private:true and type:module`);
    }
    for (const field of ["dependencies", "devDependencies", "optionalDependencies", "peerDependencies"]) {
      if (manifest[field] === undefined) continue;
      if (!object(manifest[field]) || Object.values(manifest[field]).some((value) => !specifier(value))) {
        errors.push(`${path} ${field} must map package names to nonempty version specifiers`);
      }
    }
  }
  const ui = manifests["apps/ui/package.json"] ?? {};
  const plugin = manifests["apps/openclaw/package.json"] ?? {};
  for (const name of REQUIRED_UI_DEPENDENCIES) {
    if (!specifier(ui.dependencies?.[name])) errors.push(`memory-ui requires runtime dependency ${name}`);
  }
  if (
    !specifier(ui.devDependencies?.["@tanstack/router-plugin"]) ||
    runtimeNames(ui).includes("@tanstack/router-plugin")
  ) {
    errors.push("@tanstack/router-plugin must be present only in memory-ui devDependencies");
  }
  const counts = { ui: runtimeNames(ui).length, openclaw: runtimeNames(plugin).length };
  for (const [name, count, ceiling] of [
    ["memory-ui", counts.ui, MAX_RUNTIME_DEPS],
    ["memory-openclaw", counts.openclaw, MAX_OPENCLAW_RUNTIME_DEPS],
  ]) {
    if (count > ceiling)
      errors.push(`${name} has ${count} runtime dependencies, over the ${ceiling} ceiling (GEN-EP-006)`);
  }
  const allowed = Object.keys(INSTALL_SCRIPT_ALLOWLIST).sort();
  if (
    !Array.isArray(onlyBuiltDependencies) ||
    JSON.stringify([...onlyBuiltDependencies].sort()) !== JSON.stringify(allowed)
  ) {
    errors.push(`workspace onlyBuiltDependencies must be exactly ${allowed.join(", ")} with the documented reasons`);
  }
  if (!Array.isArray(installedPackages) || installedPackages.length === 0) {
    errors.push("installed package inventory is missing or empty; install the locked dependency graph first");
  }
  const installed = Array.isArray(installedPackages) ? installedPackages : [];
  const available = new Set(installed.map((pkg) => pkg.name));
  for (const manifest of Object.values(manifests)) if (object(manifest)) available.add(manifest.name);
  for (const [path, manifest] of Object.entries(manifests)) {
    if (!object(manifest)) continue;
    for (const name of Object.keys({
      ...manifest.dependencies,
      ...manifest.devDependencies,
      ...manifest.peerDependencies,
    })) {
      if (!available.has(name)) errors.push(`${path} dependency ${name} is absent from the installed graph`);
    }
  }
  for (const manifest of [...Object.values(manifests), ...installed]) {
    if (!object(manifest)) continue;
    const phases = LIFECYCLE.filter((phase) => Object.hasOwn(manifest.scripts ?? {}, phase));
    if (phases.length > 0 && !Object.hasOwn(INSTALL_SCRIPT_ALLOWLIST, manifest.name)) {
      errors.push(
        `${manifest.name}@${manifest.version ?? "workspace"} declares install lifecycle scripts: ${phases.join(", ")} (GEN-EP-008)`,
      );
    }
  }
  return { ok: errors.length === 0, errors, counts };
}

// Inspect every real package under each pnpm virtual-store child's node_modules,
// including scoped names and distinct versions; resolve symlinks once per path.
// An empty or missing install is an error, never a zero-dependency success.
function installedInventory(root) {
  const store = join(root, "node_modules/.pnpm");
  const packages = [];
  const seen = new Set();
  const visitPackage = (dir) => {
    const path = join(dir, "package.json");
    if (!existsSync(path)) return;
    const real = realpathSync(path);
    if (seen.has(real)) return;
    seen.add(real);
    packages.push(JSON.parse(readFileSync(real, "utf8")));
  };
  const visitModules = (dir) => {
    if (!existsSync(dir)) return;
    for (const entry of readdirSync(dir)) {
      if (entry.startsWith(".")) continue;
      if (entry.startsWith("@")) {
        for (const child of readdirSync(join(dir, entry))) visitPackage(join(dir, entry, child));
      } else visitPackage(join(dir, entry));
    }
  };
  if (existsSync(store)) {
    for (const child of readdirSync(store, { withFileTypes: true })) {
      if (child.isDirectory())
        visitModules(child.name === "node_modules" ? join(store, child.name) : join(store, child.name, "node_modules"));
    }
  }
  return packages;
}

if (import.meta.url === `file://${process.argv[1]}`) {
  const root = join(dirname(fileURLToPath(import.meta.url)), "..");
  try {
    const manifests = Object.fromEntries(
      Object.keys(MANIFEST_IDENTITIES).map((path) => [
        path,
        existsSync(join(root, path)) ? JSON.parse(readFileSync(join(root, path), "utf8")) : undefined,
      ]),
    );
    const workspace = readFileSync(join(root, "pnpm-workspace.yaml"), "utf8");
    // The intentionally small YAML list is read without adding a parser dependency.
    const section = workspace.match(/^onlyBuiltDependencies:\s*\n((?:[ \t]+.*\n?)*)/m)?.[1] ?? "";
    const onlyBuiltDependencies = [...section.matchAll(/^\s*-\s*["']?([^"'\s#]+)["']?\s*(?:#.*)?$/gm)].map(
      (match) => match[1],
    );
    const result = checkDependencies({
      manifests,
      installedPackages: installedInventory(root),
      onlyBuiltDependencies,
    });
    if (!result.ok) {
      for (const error of result.errors) console.error(`check:dependencies  ${error}`);
      process.exitCode = 1;
    } else {
      console.log(
        `check:dependencies  ok - UI ${result.counts.ui}/${MAX_RUNTIME_DEPS}, Openclaw ${result.counts.openclaw}/${MAX_OPENCLAW_RUNTIME_DEPS}; installed lifecycle checked`,
      );
    }
  } catch (error) {
    console.error(`check:dependencies  ${error.message}`);
    process.exitCode = 1;
  }
}
