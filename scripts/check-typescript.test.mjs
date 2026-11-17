import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import {
  checkSchemaLibraryImports,
  checkTypeScript,
  collectFiles,
  LEGACY_UNSAFE_BASELINE,
  REQUIRED_COMPILER_FLAGS,
  SCHEMA_LIBRARY_ALLOWLIST,
} from "./check-typescript.mjs";

const profile = {
  strict: true,
  noUncheckedIndexedAccess: true,
  noImplicitOverride: true,
  exactOptionalPropertyTypes: true,
  verbatimModuleSyntax: true,
  allowImportingTsExtensions: true,
  noEmit: true,
  module: "NodeNext",
  moduleResolution: "NodeNext",
};
const file = (path, source = "export const value = 1;") => ({ path, source });
const config = (app, options = {}, include = ["src", "test", "scripts", "*.config.ts"]) => ({
  path: `apps/${app}/tsconfig.json`,
  source: JSON.stringify({
    compilerOptions: { ...profile, ...options },
    include,
  }),
});
function fixture(extra = []) {
  return {
    files: [file("apps/openclaw/src/index.ts"), file("apps/openclaw/test/index.test.ts"), ...extra],
    configs: [config("openclaw")],
    baseline: {},
  };
}
function rejects(input, pattern) {
  const result = checkTypeScript(input);
  assert.equal(result.ok, false, result.errors.join("\n"));
  assert.match(result.errors.join("\n"), pattern);
  return result;
}

test("exports the exact historical ceiling and strict profile", () => {
  assert.deepEqual(LEGACY_UNSAFE_BASELINE, {
    "apps/openclaw/src/index.test.ts": { typeAssertion: 2 },
    "apps/openclaw/test/bridge.test.ts": { typeAssertion: 2 },
  });
  assert.deepEqual(REQUIRED_COMPILER_FLAGS, [
    "strict",
    "noUncheckedIndexedAccess",
    "noImplicitOverride",
    "exactOptionalPropertyTypes",
    "verbatimModuleSyntax",
    "allowImportingTsExtensions",
    "noEmit",
  ]);
});

test("accepts strict source, colocated tests, test directories, and build scripts", () => {
  const input = fixture([file("apps/openclaw/rolldown.config.ts"), file("apps/openclaw/scripts/generate.ts")]);
  assert.deepEqual(checkTypeScript(input).errors, []);
});

test("requires compiler configurations and positive source and test coverage", () => {
  const absent = fixture();
  absent.configs = [];
  rejects(absent, /apps\/openclaw\/tsconfig.json.*missing/);
  rejects({ ...fixture(), files: [] }, /no authored source/);
  const noTests = fixture();
  noTests.files = noTests.files.filter((entry) => !entry.path.includes(".test."));
  rejects(noTests, /no authored tests/);
});

for (const flag of Object.keys(profile).filter((key) => profile[key] === true)) {
  test(`rejects omitted or disabled ${flag}`, () => {
    for (const value of [undefined, false]) {
      const input = fixture();
      const options = { ...profile, [flag]: value };
      input.configs[0] = {
        path: "apps/openclaw/tsconfig.json",
        source: JSON.stringify({ compilerOptions: options, include: ["src", "test"] }),
      };
      rejects(input, new RegExp(flag));
    }
  });
}

test("rejects strict subflag overrides and requires NodeNext in every config", () => {
  const weak = fixture();
  weak.configs[0] = config("openclaw", { strictNullChecks: false });
  rejects(weak, /strictNullChecks/);
  const resolution = fixture();
  resolution.configs[0] = config("openclaw", { module: "ESNext", moduleResolution: "Bundler" });
  rejects(resolution, /NodeNext/);
});

test("rejects omitted source, test, and config script files using compiler inclusion semantics", () => {
  for (const path of ["src/extra.ts", "test/extra.test.ts", "scripts/tool.ts", "rolldown.config.ts"]) {
    const input = fixture([file(`apps/openclaw/${path}`)]);
    input.configs[0] = {
      path: "apps/openclaw/tsconfig.json",
      source: JSON.stringify({ compilerOptions: profile, files: ["src/index.ts", "test/index.test.ts"] }),
    };
    rejects(input, new RegExp(path.replaceAll(".", "\\.")));
  }
  const excluded = fixture([file("apps/openclaw/src/hidden.ts")]);
  excluded.configs[0] = {
    path: "apps/openclaw/tsconfig.json",
    source: JSON.stringify({ compilerOptions: profile, include: ["src", "test"], exclude: ["src/hidden.ts"] }),
  };
  rejects(excluded, /hidden.ts.*not included/);
});

test("resolves inherited JSONC compiler profiles without touching the filesystem", () => {
  const input = fixture();
  input.configs.push({
    path: "tsconfig.base.json",
    source: `// shared\n${JSON.stringify({ compilerOptions: profile })}`,
  });
  input.configs[0] = {
    path: "apps/openclaw/tsconfig.json",
    source: '{ "extends": "../../tsconfig.base.json", "include": ["src", "test"] }',
  };
  assert.deepEqual(checkTypeScript(input).errors, []);
});

test("reports malformed compiler configurations", () => {
  const input = fixture();
  input.configs[0].source = "{ broken";
  rejects(input, /tsconfig.json/);
});

for (const [source, category, count] of [
  ["let value: any; type Values = Array<any>;", "any", 2],
  ["value!.child!; class C { value!: string; }", "nonNull", 3],
  ["value as string; value as unknown as Item;", "typeAssertion", 3],
  ["const value = <string>input;", "typeAssertion", 1],
  ["try { action(); } catch { /* not handling a failure */ }", "emptyCatch", 1],
]) {
  test(`counts ${category} with the TypeScript AST`, () => {
    const path = "apps/openclaw/src/unsafe.ts";
    const result = rejects(fixture([file(path, source)]), new RegExp(category));
    assert.equal(result.counts[path][category], count);
  });
}

test("does not count comments, strings, regexes, import aliases, logical negation, satisfies, or as const", () => {
  const source = `
    import { value as renamed } from "package";
    // any value! as unknown as Thing; try {} catch {}
    const text = "any value! as Thing import('./missing')";
    const pattern = /any! as unknown as Thing/;
    const object = { text, renamed, pattern } as const;
    const checked = object satisfies object;
    const negative = !checked;
  `;
  assert.deepEqual(checkTypeScript(fixture([file("apps/openclaw/src/safe.ts", source)])).errors, []);
});

test("checks TSX and declaration files, including test files", () => {
  for (const path of [
    "apps/openclaw/src/widget.tsx",
    "apps/openclaw/src/widget.test.ts",
    "apps/openclaw/src/widget.d.ts",
    "apps/openclaw/vendor/new.ts",
  ]) {
    rejects(fixture([file(path, "export type Unsafe = any;")]), /any/);
  }
});

test("accepts only exact per-file historical counts", () => {
  const path = "apps/openclaw/src/index.test.ts";
  const input = fixture([file(path, "value as A; value as B;")]);
  input.baseline = { [path]: { typeAssertion: 2 } };
  assert.deepEqual(checkTypeScript(input).errors, []);
  input.files.at(-1).source += "value as C;";
  rejects(input, /typeAssertion.*3.*2/);
  input.files.at(-1).source = "value as A;";
  rejects(input, /stale.*typeAssertion.*1.*2/);
  input.baseline = { [path]: { typeAssertion: 1 } };
  assert.deepEqual(checkTypeScript(input).errors, []);
});

test("refuses stale, relocated, enlarged, zero, and unrecognized baseline entries", () => {
  const path = "apps/openclaw/src/index.test.ts";
  for (const baseline of [
    { [path]: { typeAssertion: 4 } },
    { "apps/openclaw/src/index.ts": { any: 1 } },
    { "apps/openclaw/src/new.ts": { typeAssertion: 1 } },
    { [path]: { typeAssertion: 5 } },
    { [path]: { typeAssertion: 0 } },
    { [path]: { other: 1 } },
    { [path]: {} },
  ])
    rejects({ ...fixture(), baseline }, /baseline/);
});

for (const source of [
  'import { value } from "./other";',
  'import "./other";',
  'export { value } from "./other";',
  'export * from "./other";',
  'const loaded = import("./other");',
  "const loaded = import(`./other`);",
  'import value = require("./other");',
  'import type { Value } from "./other";',
  'type Value = import("./other").Value;',
  'import { value } from "./other.js";',
]) {
  test(`rejects a source specifier without its real TypeScript extension: ${source}`, () => {
    rejects(
      fixture([file("apps/openclaw/src/importer.ts", source), file("apps/openclaw/src/other.ts")]),
      /explicit.*\.ts/,
    );
  });
}

test("accepts explicit TS/TSX, actual JavaScript, assets, package imports, and declared vendor mjs", () => {
  const input = fixture([
    file(
      "apps/openclaw/src/importer.ts",
      `
      import "./other.ts";
      export * from "./view.tsx";
      const dynamic = import("./actual.js");
      import "./style.css";
      import "package/subpath";
      import "node:fs";
    `,
    ),
    file("apps/openclaw/src/other.ts"),
    file("apps/openclaw/src/view.tsx"),
    file("apps/openclaw/src/actual.js"),
    file("apps/openclaw/src/style.css", "body {}"),
  ]);
  assert.deepEqual(checkTypeScript(input).errors, []);
});

test("does not mistake strings, comments, regular expressions, or import.meta for imports", () => {
  const source = `
    const a = "import x from './absent'";
    const b = /import.*from/;
    // export * from './absent';
    /* import('./absent') */
    const url = import.meta.url;
  `;
  assert.deepEqual(checkTypeScript(fixture([file("apps/openclaw/src/importer.ts", source)])).errors, []);
});

test("rejects missing relative targets, including fabricated JS exceptions", () => {
  rejects(fixture([file("apps/openclaw/src/importer.ts", 'import "./missing.js";')]), /missing.js.*does not exist/);
  rejects(fixture([file("apps/openclaw/src/importer.ts", 'import "./missing.ts";')]), /missing.ts.*does not exist/);
});

test("checks authored MTS unsafe patterns, imports, and exact declaration exemptions", () => {
  const path = "apps/openclaw/src/module.mts";
  const unsafe = rejects(fixture([file(path, "export type Unsafe = any;")]), /module.mts.*unsafe any/);
  assert.equal(unsafe.counts[path].any, 1);
  rejects(fixture([file(path, 'import "./missing.mts";')]), /missing.mts.*does not exist/);
  rejects(
    fixture([file(path, 'import "./other.mjs";'), file("apps/openclaw/src/other.mts")]),
    /explicit source.*\.mts/,
  );
  const explicit = fixture([file(path, 'import "./other.mts";'), file("apps/openclaw/src/other.mts")]);
  assert.deepEqual(checkTypeScript(explicit).errors, []);
  rejects(fixture([file("apps/openclaw/vendor/other.d.mts", "export type Unsafe = any;")]), /unsafe any/);
});

test("counts MTS source and tests as positive coverage and requires their compiler inclusion", () => {
  const input = fixture();
  for (const entry of input.files) {
    if (entry.path.startsWith("apps/openclaw/")) entry.path = entry.path.replace(/\.ts$/, ".mts");
  }
  assert.deepEqual(checkTypeScript(input).errors, []);
  for (const path of ["src/extra.mts", "test/extra.test.mts", "scripts/tool.mts"]) {
    const omitted = fixture([file(`apps/openclaw/${path}`)]);
    omitted.configs[0] = {
      path: "apps/openclaw/tsconfig.json",
      source: JSON.stringify({ compilerOptions: profile, files: ["src/index.ts", "test/index.test.ts"] }),
    };
    rejects(omitted, new RegExp(`${path.replaceAll(".", "\\.")}.*not included`));
  }
  const declarationsOnly = fixture();
  declarationsOnly.files = declarationsOnly.files.filter((entry) => entry.path !== "apps/openclaw/src/index.ts");
  declarationsOnly.files.push(file("apps/openclaw/src/only.d.mts", "export declare const value: string;"));
  rejects(declarationsOnly, /openclaw.*no authored source/);
});

test("collects CTS source and explicitly rejects its CommonJS module format", () => {
  const root = mkdtempSync(join(tmpdir(), "typescript-guard-"));
  try {
    mkdirSync(join(root, "apps"));
    writeFileSync(join(root, "apps/module.cts"), "export type Unsafe = any;");
    const files = [];
    collectFiles(root, "apps", files, []);
    assert.deepEqual(files, [file("apps/module.cts", "export type Unsafe = any;")]);
    rejects(fixture([file("apps/openclaw/src/module.cts", files[0].source)]), /module.cts.*ESM.*GEN-EP-003/);
  } finally {
    rmSync(root, { recursive: true, force: true });
  }
});

test("requires Effect Schema and rejects alternative schema-library imports throughout authored code", () => {
  assert.deepEqual(SCHEMA_LIBRARY_ALLOWLIST, []);
  assert.deepEqual(
    checkTypeScript(
      fixture([
        file("apps/openclaw/src/schema.ts", 'import { Schema } from "effect"; import * as S from "effect/Schema";'),
      ]),
    ).errors,
    [],
  );
  for (const specifier of [
    "zod",
    "zod/v4",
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
  ]) {
    rejects(
      fixture([file("apps/openclaw/src/schema.test.mts", `import "${specifier}";`)]),
      /GEN-TS-001.*Effect Schema/,
    );
  }
  for (const source of [
    'export * from "zod";',
    'const schema = import("valibot");',
    'type Schema = import("zod").ZodType;',
    'import Schema = require("zod");',
  ]) {
    rejects(fixture([file("apps/openclaw/src/schema.ts", source)]), /GEN-TS-001/);
  }
});

test("requires exact, reasoned, live file-level schema exceptions", () => {
  const imports = [{ path: "apps/openclaw/source.config.ts", imports: ["zod/v4"] }];
  const allowance = [{ path: "apps/openclaw/source.config.ts", reason: "Framework config requires Zod." }];
  assert.deepEqual(checkSchemaLibraryImports(imports, allowance), []);
  for (const entries of [
    [{ path: "apps/openclaw/source.config.ts", reason: "" }],
    [{ path: "apps/openclaw/source.config.ts", reason: "   " }],
    [{ path: "apps/openclaw/*.ts", reason: "Framework requires Zod." }],
    [...allowance, ...allowance],
  ]) {
    assert.match(checkSchemaLibraryImports(imports, entries).join("\n"), /schema.*allowlist|schema.*exception/);
  }
  assert.match(checkSchemaLibraryImports([], allowance).join("\n"), /stale schema/);
  assert.match(
    checkSchemaLibraryImports([{ path: allowance[0].path, imports: ["effect"] }], allowance).join("\n"),
    /stale schema/,
  );
  assert.match(
    checkSchemaLibraryImports([{ path: "apps/openclaw/another.ts", imports: ["zod"] }], allowance).join("\n"),
    /another.ts.*GEN-TS-001/,
  );
});

test("does not mistake schema-library strings and comments for imports", () => {
  assert.deepEqual(
    checkTypeScript(
      fixture([
        file("apps/openclaw/src/schema.ts", 'const name = "zod"; /* import "valibot"; */ // export * from "yup";'),
      ]),
    ).errors,
    [],
  );
});
