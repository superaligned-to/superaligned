#!/usr/bin/env node
import { readdirSync, readFileSync } from "node:fs";
import { dirname, join, posix, resolve } from "node:path";
import { fileURLToPath, pathToFileURL } from "node:url";
import ts from "typescript";

// GEN-EP-006 / GEN-TS-003: only existing Openclaw test adapters have debt.
// These exact per-file counts may only shrink; moving debt to another file or
// retaining a higher count after a cleanup fails.
export const LEGACY_UNSAFE_BASELINE = Object.freeze({
  "apps/openclaw/src/index.test.ts": Object.freeze({ typeAssertion: 2 }),
  "apps/openclaw/test/bridge.test.ts": Object.freeze({ typeAssertion: 2 }),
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
const isAuthoredTypeScript = (path) => path.startsWith("apps/") && /\.(?:tsx?|mts|cts)$/.test(path);
const normalized = (path) => posix.normalize(path.replaceAll("\\", "/")).replace(/^\.\//, "");
const absolute = (path) => posix.resolve("/", path);
const emptyCounts = () => ({ any: 0, nonNull: 0, typeAssertion: 0, emptyCatch: 0 });
const packageName = (specifier) =>
  specifier
    .split("/")
    .slice(0, specifier.startsWith("@") ? 2 : 1)
    .join("/");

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
  const apps = new Set(["openclaw", ...authored.map((file) => file.path.split("/")[1])]);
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
    for (const path of [primaryPath]) {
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
      const included = new Set(parsed.fileNames.map(absolute));
      for (const file of workspace) {
        if (!included.has(absolute(file.path)))
          errors.push(`${file.path}: not included by ${path}; check source, tests, and scripts together`);
      }
    }
  }
}

/**
 * GEN-EP-002/003/005/006/007, GEN-TS-001/003 structural guard.
 * Paths are repository-relative. `files` is the complete app file inventory;
 * authored TS/TSX/MTS/CTS is parsed, while JS/assets/declarations prove imports.
 * `configs` contains tsconfig JSON/JSONC files, including inherited configs.
 * This does not replace tsc --noEmit: compiler diagnostics run in the checks.
 */
export function checkTypeScript({ files, configs, baseline = LEGACY_UNSAFE_BASELINE }) {
  const normalizedFiles = files.map((file) => ({ ...file, path: normalized(file.path) }));
  const normalizedConfigs = configs.map((file) => ({ ...file, path: normalized(file.path) }));
  const inventory = new Set(normalizedFiles.map((file) => file.path));
  const errors = [];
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
      const source = isConfig || /\.(?:ts|tsx|mts|cts)$/.test(path) ? readFileSync(join(root, path), "utf8") : "";
      (isConfig ? configs : files).push({ path, source });
    }
  }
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
  const result = checkTypeScript({ files, configs });
  for (const error of result.errors) console.error(`check:typescript  ${error}`);
  if (!result.ok) process.exitCode = 1;
  else console.log(`check:typescript  ok - ${Object.keys(result.counts).length} authored TypeScript files`);
}
