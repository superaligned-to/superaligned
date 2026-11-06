#!/usr/bin/env node
import { existsSync, readdirSync, readFileSync, realpathSync } from "node:fs";
import { dirname, join, posix, relative, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import ts from "typescript";

// GEN-EP-006 / GEN-TS-003: only existing Openclaw test adapters have debt.
// These exact per-file counts may only shrink; moving debt to another file or
// retaining a higher count after a cleanup fails. New UI code has no allowance.
export const LEGACY_UNSAFE_BASELINE = Object.freeze({
  "apps/openclaw/src/index.test.ts": Object.freeze({ typeAssertion: 4 }),
  "apps/openclaw/test/bridge.test.ts": Object.freeze({ typeAssertion: 3 }),
});
export const REQUIRED_COMPILER_FLAGS = Object.freeze([
  "strict",
  "noUncheckedIndexedAccess",
  "noImplicitOverride",
  "exactOptionalPropertyTypes",
  "verbatimModuleSyntax",
  "allowImportingTsExtensions",
  "noEmit",
]);
// This pair is a pinned upstream SDK bundle and its companion declaration, not
// an exemption for arbitrary files placed in an apps/*/vendor directory.
export const IMMUTABLE_VENDOR_FILES = Object.freeze([
  "apps/openclaw/vendor/aclp-sdk.mjs",
  "apps/openclaw/vendor/aclp-sdk.d.mts",
]);
// GEN-TS-001: only framework-required files may be listed, with their reason.
export const SCHEMA_LIBRARY_ALLOWLIST = Object.freeze([]);
const ALTERNATIVE_SCHEMA_LIBRARIES = new Set([
  "zod",
  "valibot",
  "yup",
  "joi",
  "@hapi/joi",
  "ajv",
  "io-ts",
  "runtypes",
  "superstruct",
  "arktype",
  "@sinclair/typebox",
  "@vinejs/vine",
  "typia",
]);
const EXCLUDED_FILES = new Set([...IMMUTABLE_VENDOR_FILES, "apps/ui/src/routeTree.gen.ts"]);
const CATEGORIES = ["any", "nonNull", "typeAssertion", "emptyCatch"];
const STRICT_SUBFLAGS = [
  "noImplicitAny",
  "noImplicitThis",
  "strictNullChecks",
  "strictFunctionTypes",
  "strictBindCallApply",
  "strictPropertyInitialization",
  "alwaysStrict",
  "useUnknownInCatchVariables",
  "strictBuiltinIteratorReturn",
];
const SKIP_DIRECTORIES = new Set(["node_modules", "dist", "build", "coverage", ".git"]);
const isAuthoredTypeScript = (path) =>
  path.startsWith("apps/") && /\.(?:tsx?|mts|cts)$/.test(path) && !EXCLUDED_FILES.has(path);
const normalized = (path) => posix.normalize(path.replaceAll("\\", "/")).replace(/^\.\//, "");
const absolute = (path) => posix.resolve("/", path);
const emptyCounts = () => ({ any: 0, nonNull: 0, typeAssertion: 0, emptyCatch: 0 });
const packageName = (specifier) =>
  specifier
    .split("/")
    .slice(0, specifier.startsWith("@") ? 2 : 1)
    .join("/");
const featureOwner = (path) => path.match(/^apps\/ui\/src\/(?:features\/[^/]+|graph)(?=\/|$)/)?.[0];

function inspectSource(file) {
  const source = ts.createSourceFile(
    file.path,
    file.source,
    ts.ScriptTarget.Latest,
    true,
    file.path.endsWith(".tsx") ? ts.ScriptKind.TSX : ts.ScriptKind.TS,
  );
  const counts = emptyCounts();
  const imports = [];
  const addImport = (node) => {
    if (node && (ts.isStringLiteral(node) || ts.isNoSubstitutionTemplateLiteral(node))) imports.push(node.text);
  };
  const visit = (node) => {
    if (node.kind === ts.SyntaxKind.AnyKeyword) counts.any++;
    if (
      ts.isNonNullExpression(node) ||
      ((ts.isPropertyDeclaration(node) || ts.isVariableDeclaration(node)) && node.exclamationToken)
    )
      counts.nonNull++;
    if (ts.isAsExpression(node) || ts.isTypeAssertionExpression(node)) {
      // `as const` preserves a literal type; every other assertion bypasses
      // checking. Both nodes of `value as unknown as T` count, intentionally.
      if (
        !(
          ts.isTypeReferenceNode(node.type) &&
          ts.isIdentifier(node.type.typeName) &&
          node.type.typeName.text === "const"
        )
      ) {
        counts.typeAssertion++;
      }
    }
    if (ts.isCatchClause(node) && node.block.statements.length === 0) counts.emptyCatch++;
    if (ts.isImportDeclaration(node) || ts.isExportDeclaration(node)) addImport(node.moduleSpecifier);
    if (ts.isExternalModuleReference(node)) addImport(node.expression);
    if (ts.isCallExpression(node) && node.expression.kind === ts.SyntaxKind.ImportKeyword) addImport(node.arguments[0]);
    if (ts.isImportTypeNode(node) && ts.isLiteralTypeNode(node.argument)) addImport(node.argument.literal);
    ts.forEachChild(node, visit);
  };
  visit(source);
  return { counts, imports, diagnostics: source.parseDiagnostics };
}

function checkImports(path, imports, inventory, errors) {
  for (const specifier of imports) {
    if (!specifier.startsWith("./") && !specifier.startsWith("../")) continue;
    const target = normalized(posix.join(posix.dirname(path), specifier));
    const extension = posix.extname(target);
    const sourceExtensions = { ".mjs": [".mts"], ".cjs": [".cts"], ".js": [".ts", ".tsx"], ".jsx": [".tsx"] };
    const sourceTarget = sourceExtensions[extension]
      ?.map((suffix) => target.slice(0, -extension.length) + suffix)
      .find((candidate) => inventory.has(candidate));
    if (!extension || (sourceTarget && !inventory.has(target))) {
      errors.push(
        `${path}: relative import ${JSON.stringify(specifier)} must use the explicit source .ts/.tsx/.mts extension${sourceTarget ? ` (${sourceTarget})` : ""}`,
      );
      continue;
    }
    // Actual JavaScript is legitimate, and a declaration-backed SDK may be
    // supplied at packaging time. No blanket .js alias for a TS source exists.
    const declaredModule = target.endsWith(".mjs") && inventory.has(`${target.slice(0, -4)}.d.mts`);
    if (!inventory.has(target) && !declaredModule) {
      errors.push(`${path}: relative import ${JSON.stringify(specifier)} does not exist in the source inventory`);
    }
  }
}

/**
 * Accepts inspected { path, imports } entries so the mandatory schema policy
 * shares the source AST pass. Exceptions are exact framework-owned files.
 */
export function checkSchemaLibraryImports(files, allowlist = SCHEMA_LIBRARY_ALLOWLIST) {
  const errors = [];
  const allowed = new Set();
  const used = new Set();
  for (const entry of allowlist) {
    if (
      !entry ||
      typeof entry.path !== "string" ||
      !isAuthoredTypeScript(entry.path) ||
      entry.path !== normalized(entry.path) ||
      /[*?[\]{}]/.test(entry.path) ||
      typeof entry.reason !== "string" ||
      !entry.reason.trim() ||
      allowed.has(entry.path)
    ) {
      errors.push(
        "GEN-TS-001: invalid or duplicate schema-library allowlist exception; require an exact authored file and reason",
      );
      continue;
    }
    allowed.add(entry.path);
  }
  for (const { path, imports } of files) {
    for (const specifier of imports) {
      if (!ALTERNATIVE_SCHEMA_LIBRARIES.has(packageName(specifier))) continue;
      if (allowed.has(path)) used.add(path);
      else
        errors.push(
          `${path}: GEN-TS-001 requires Effect Schema; alternative schema library ${JSON.stringify(specifier)} needs a reasoned framework exception`,
        );
    }
  }
  for (const path of allowed) {
    if (!used.has(path)) errors.push(`${path}: stale schema-library exception; remove the allowlist entry`);
  }
  return errors;
}

function packageContracts(manifests, errors) {
  const contracts = new Map();
  for (const { path, source } of manifests) {
    try {
      const manifest = JSON.parse(source);
      if (typeof manifest.name !== "string" || !manifest.name) {
        errors.push(`${path}: package manifest must declare its name for FE-WEB-003`);
        continue;
      }
      const exports = manifest.exports;
      const subpaths =
        exports &&
        typeof exports === "object" &&
        !Array.isArray(exports) &&
        Object.keys(exports).some((key) => key.startsWith("."));
      contracts.set(manifest.name, {
        root: posix.dirname(path),
        exports: subpaths ? exports : { ".": Object.hasOwn(manifest, "exports") ? exports : "./index.js" },
      });
    } catch (error) {
      errors.push(`${path}: invalid package manifest for FE-WEB-003: ${error.message}`);
    }
  }
  return contracts;
}

const exportTargets = (value) => {
  if (typeof value === "string") return [value];
  if (!value || typeof value !== "object") return [];
  return Object.values(value).flatMap(exportTargets);
};
const matchesExport = (pattern, value) => {
  const star = pattern.indexOf("*");
  return star < 0
    ? pattern === value
    : value.length >= pattern.length - 1 &&
        value.startsWith(pattern.slice(0, star)) &&
        value.endsWith(pattern.slice(star + 1));
};

function exportedSubpath(exports, subpath) {
  if (Object.hasOwn(exports, subpath)) return exportTargets(exports[subpath]).length > 0;
  // Node chooses the most-specific matching pattern, including null blocks.
  const patterns = Object.keys(exports)
    .filter((key) => key.includes("*") && matchesExport(key, subpath))
    .sort((left, right) => right.indexOf("*") - left.indexOf("*") || right.length - left.length);
  return patterns.length > 0 && exportTargets(exports[patterns[0]]).length > 0;
}

function checkUiBoundaries(path, imports, contracts, errors) {
  if (!path.startsWith("apps/ui/")) return;
  for (const specifier of imports) {
    if (specifier.startsWith("./") || specifier.startsWith("../")) {
      const target = normalized(posix.join(posix.dirname(path), specifier));
      const owner = featureOwner(target);
      if (owner && owner !== featureOwner(path) && !/^index\.(?:tsx?|mts)$/.test(posix.relative(owner, target))) {
        errors.push(
          `${path}: FE-WEB-003 requires the public ${owner}/index.ts entry point, not ${JSON.stringify(specifier)}`,
        );
      }
      for (const contract of contracts.values()) {
        if (
          contract.root.includes("node_modules") ||
          !target.startsWith(`${contract.root}/`) ||
          path.startsWith(`${contract.root}/`)
        )
          continue;
        const publicTarget = Object.entries(contract.exports).some(([subpath, value]) =>
          exportTargets(value).some((entry) => {
            if (!entry.startsWith("./")) return false;
            const pattern = normalized(posix.join(contract.root, entry));
            if (!matchesExport(pattern, target)) return false;
            const star = pattern.indexOf("*");
            const wildcard = star < 0 ? "" : target.slice(star, target.length - (pattern.length - star - 1));
            return exportedSubpath(contract.exports, subpath.replaceAll("*", wildcard));
          }),
        );
        if (!publicTarget)
          errors.push(`${path}: FE-WEB-003 requires a package public export, not ${JSON.stringify(specifier)}`);
      }
    } else {
      const name = packageName(specifier);
      const contract = contracts.get(name);
      if (!contract) continue;
      const subpath = specifier === name ? "." : `.${specifier.slice(name.length)}`;
      if (!exportedSubpath(contract.exports, subpath)) {
        errors.push(
          `${path}: FE-WEB-003 package import ${JSON.stringify(specifier)} is not exported by ${name}/package.json`,
        );
      }
    }
  }
}

function checkBaseline(baseline, counts, errors) {
  for (const [path, allowance] of Object.entries(baseline)) {
    const ceiling = LEGACY_UNSAFE_BASELINE[path];
    if (
      !ceiling ||
      !allowance ||
      typeof allowance !== "object" ||
      Array.isArray(allowance) ||
      !Object.keys(allowance).length
    ) {
      errors.push(`${path}: invalid legacy unsafe baseline entry`);
      continue;
    }
    for (const [category, limit] of Object.entries(allowance)) {
      if (
        !CATEGORIES.includes(category) ||
        !Number.isSafeInteger(limit) ||
        limit <= 0 ||
        limit > (ceiling[category] ?? 0)
      ) {
        errors.push(`${path}: invalid or enlarged legacy baseline ${category}=${limit}`);
      }
    }
    if (!counts[path]) errors.push(`${path}: stale legacy baseline; authored file is missing`);
  }
  for (const [path, actual] of Object.entries(counts)) {
    for (const category of CATEGORIES) {
      const limit = baseline[path]?.[category] ?? 0;
      if (actual[category] > limit)
        errors.push(`${path}: unsafe ${category} count ${actual[category]} exceeds baseline ${limit}`);
      if (actual[category] < limit)
        errors.push(
          `${path}: stale baseline ${category}; actual ${actual[category]}, baseline ${limit}; shrink the baseline`,
        );
    }
  }
}

// A virtual parse host keeps the checker a plain function: glob/exclude/files
// and JSONC/extends are interpreted by TypeScript, never approximated by regex.
function configHost(contents) {
  const directories = new Map();
  const directory = (path) => {
    if (!directories.has(path)) directories.set(path, { files: new Set(), directories: new Set() });
    return directories.get(path);
  };
  for (const path of contents.keys()) {
    let parent = posix.dirname(path);
    directory(parent).files.add(posix.basename(path));
    while (parent !== "/") {
      const child = posix.basename(parent);
      parent = posix.dirname(parent);
      directory(parent).directories.add(child);
    }
  }
  return {
    useCaseSensitiveFileNames: true,
    fileExists: (path) => contents.has(absolute(path)),
    readFile: (path) => contents.get(absolute(path)),
    readDirectory: (path, extensions, excludes, includes, depth) =>
      ts.matchFiles(
        path,
        extensions,
        excludes,
        includes,
        true,
        "/",
        depth,
        (name) => {
          const entry = directories.get(absolute(name));
          return { files: [...(entry?.files ?? [])], directories: [...(entry?.directories ?? [])] };
        },
        (name) => name,
      ),
  };
}

function checkCompilerConfigs(files, configs, errors) {
  const contents = new Map([...files, ...configs].map((file) => [absolute(file.path), file.source]));
  const host = configHost(contents);
  const authored = files.filter((file) => isAuthoredTypeScript(file.path));
  const apps = new Set(["ui", "openclaw", ...authored.map((file) => file.path.split("/")[1])]);
  for (const app of apps) {
    const primaryPath = `apps/${app}/tsconfig.json`;
    const workspace = authored.filter((file) => file.path.startsWith(`apps/${app}/`));
    if (
      !workspace.some(
        (file) =>
          file.path.startsWith(`apps/${app}/src/`) &&
          !/\.(?:test|spec)\.(?:tsx?|mts|cts)$/.test(file.path) &&
          !/\.d\.(?:ts|mts|cts)$/.test(file.path),
      )
    ) {
      errors.push(`${primaryPath}: no authored source under src is present`);
    }
    if (
      !workspace.some(
        (file) => /\.(?:test|spec)\.(?:tsx?|mts|cts)$/.test(file.path) || /^apps\/[^/]+\/tests?\//.test(file.path),
      )
    ) {
      errors.push(`${primaryPath}: no authored tests are present`);
    }
    const paths =
      app === "ui" ? [primaryPath, "apps/ui/tsconfig.node.json", "apps/ui/tsconfig.test.json"] : [primaryPath];
    for (const path of paths) {
      const config = configs.find((entry) => entry.path === path);
      if (!config) {
        errors.push(`${path}: required compiler configuration is missing`);
        continue;
      }
      const raw = ts.parseConfigFileTextToJson(path, config.source);
      if (raw.error) {
        errors.push(`${path}: ${ts.flattenDiagnosticMessageText(raw.error.messageText, " ")}`);
        continue;
      }
      const parsed = ts.parseJsonConfigFileContent(
        raw.config,
        host,
        absolute(`apps/${app}`),
        undefined,
        absolute(path),
      );
      for (const diagnostic of parsed.errors)
        errors.push(`${path}: ${ts.flattenDiagnosticMessageText(diagnostic.messageText, " ")}`);
      for (const flag of REQUIRED_COMPILER_FLAGS) {
        if (parsed.options[flag] !== true)
          errors.push(`${path}: required compiler flag ${flag} must be true (GEN-EP-002)`);
      }
      for (const flag of STRICT_SUBFLAGS) {
        if (parsed.options[flag] === false) errors.push(`${path}: ${flag}=false weakens the required strict profile`);
      }
      if (
        parsed.options.module !== ts.ModuleKind.NodeNext ||
        parsed.options.moduleResolution !== ts.ModuleResolutionKind.NodeNext
      ) {
        errors.push(`${path}: module and moduleResolution must both be NodeNext (GEN-EP-002)`);
      }
      const nodeConfig = path === "apps/ui/tsconfig.node.json";
      if (nodeConfig && parsed.options.rewriteRelativeImportExtensions !== true) {
        errors.push(`${path}: required compiler flag rewriteRelativeImportExtensions must be true (GEN-EP-003)`);
      }
      if (path === "apps/ui/tsconfig.test.json") {
        if (!parsed.options.types?.includes("node")) {
          errors.push(`${path}: browser test profile must provide Node types`);
        }
        if (!parsed.options.lib?.includes("lib.dom.d.ts")) {
          errors.push(`${path}: browser test profile must provide DOM libraries`);
        }
        if (!parsed.options.lib?.some((lib) => lib === "lib.es2024.d.ts" || lib === "lib.esnext.d.ts")) {
          errors.push(`${path}: browser test profile must provide ES2024 or ESNext libraries`);
        }
      }
      const included = new Set(parsed.fileNames.map(absolute));
      for (const file of workspace) {
        // NodeNext owns tooling, out-of-src tests, and the development proxy.
        // Browser tests inherit the browser profile but have a separate root
        // file set and Node test types; neither profile can conceal omissions.
        if (app === "ui") {
          const nodeOwned = !file.path.startsWith("apps/ui/src/") || file.path === "apps/ui/src/dev-proxy.ts";
          const testOwned = !nodeOwned && /\.(?:test|spec)\.(?:tsx?|mts|cts)$/.test(file.path);
          if (path === primaryPath && testOwned && included.has(absolute(file.path))) {
            errors.push(`${file.path}: production ${primaryPath} must exclude tests; use the test profile`);
          }
          const owner = nodeOwned
            ? "apps/ui/tsconfig.node.json"
            : testOwned
              ? "apps/ui/tsconfig.test.json"
              : primaryPath;
          if (path !== owner) continue;
        }
        if (!included.has(absolute(file.path)))
          errors.push(`${file.path}: not included by ${path}; check source, tests, and scripts together`);
      }
    }
  }
}

/**
 * GEN-EP-002/003/005/006/007, GEN-TS-001/003, FE-WEB-003 structural guard.
 * Paths are repository-relative. `files` is the complete app file inventory;
 * authored TS/TSX/MTS/CTS is parsed, while JS/assets/declarations prove imports.
 * `configs` contains tsconfig JSON/JSONC files, including inherited configs.
 * Optional `manifests` contains { path, source } package.json export contracts.
 * This does not replace tsc --noEmit: compiler diagnostics run in the gate.
 */
export function checkTypeScript({ files, configs, baseline = LEGACY_UNSAFE_BASELINE, manifests = [] }) {
  const normalizedFiles = files.map((file) => ({ ...file, path: normalized(file.path) }));
  const normalizedConfigs = configs.map((file) => ({ ...file, path: normalized(file.path) }));
  const inventory = new Set(normalizedFiles.map((file) => file.path));
  const errors = [];
  const contracts = packageContracts(
    manifests.map((file) => ({ ...file, path: normalized(file.path) })),
    errors,
  );
  const imports = [];
  const counts = {};
  for (const file of normalizedFiles.filter((entry) => isAuthoredTypeScript(entry.path))) {
    if (file.path.endsWith(".cts")) errors.push(`${file.path}: authored CommonJS .cts violates ESM-only GEN-EP-003`);
    const inspected = inspectSource(file);
    counts[file.path] = inspected.counts;
    for (const diagnostic of inspected.diagnostics)
      errors.push(`${file.path}: ${ts.flattenDiagnosticMessageText(diagnostic.messageText, " ")}`);
    checkImports(file.path, inspected.imports, inventory, errors);
    imports.push({ path: file.path, imports: inspected.imports });
    checkUiBoundaries(file.path, inspected.imports, contracts, errors);
  }
  errors.push(...checkSchemaLibraryImports(imports));
  checkBaseline(baseline, counts, errors);
  checkCompilerConfigs(normalizedFiles, normalizedConfigs, errors);
  return { ok: errors.length === 0, errors, counts };
}

export function collectFiles(root, directory, files, configs) {
  for (const entry of readdirSync(join(root, directory), { withFileTypes: true })) {
    if (SKIP_DIRECTORIES.has(entry.name)) continue;
    const path = `${directory}/${entry.name}`;
    if (entry.isDirectory()) collectFiles(root, path, files, configs);
    else if (entry.isFile()) {
      const isConfig = /^tsconfig(?:\.[^.]+)*\.json$/.test(entry.name);
      const source =
        isConfig || entry.name === "package.json" || /\.(?:ts|tsx|mts|cts)$/.test(path)
          ? readFileSync(join(root, path), "utf8")
          : "";
      (isConfig ? configs : files).push({ path, source });
    }
  }
}

function collectPackageManifests(root, files) {
  const ui = files.find((file) => file.path === "apps/ui/package.json");
  if (!ui) return [];
  const manifests = [ui];
  const manifest = JSON.parse(ui.source);
  for (const name of Object.keys({ ...manifest.dependencies, ...manifest.devDependencies })) {
    const path = ["apps/ui/node_modules", "node_modules"]
      .map((directory) => join(root, directory, name, "package.json"))
      .find(existsSync);
    if (!path)
      throw new Error(`Missing installed package manifest for ${name}; install dependencies before check:typescript`);
    manifests.push({
      path: normalized(relative(root, realpathSync(path))),
      source: readFileSync(path, "utf8"),
    });
  }
  return manifests;
}

if (process.argv[1] && import.meta.url === pathToFileURL(resolve(process.argv[1])).href) {
  const root = resolve(dirname(fileURLToPath(import.meta.url)), "..");
  const files = [];
  const configs = [];
  collectFiles(root, "apps", files, configs);
  // Include root shared profiles so relative `extends` remains checkable.
  for (const entry of readdirSync(root, { withFileTypes: true })) {
    if (entry.isFile() && /^tsconfig(?:\.[^.]+)*\.json$/.test(entry.name))
      configs.push({ path: entry.name, source: readFileSync(join(root, entry.name), "utf8") });
  }
  const result = checkTypeScript({ files, configs, manifests: collectPackageManifests(root, files) });
  for (const error of result.errors) console.error(`check:typescript  ${error}`);
  if (!result.ok) process.exitCode = 1;
  else console.log(`check:typescript  ok - ${Object.keys(result.counts).length} authored TypeScript files`);
}
