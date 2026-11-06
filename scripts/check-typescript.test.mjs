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
    ...(app === "ui"
      ? { exclude: ["src/**/*.test.ts", "src/**/*.test.tsx", "src/**/*.test.mts", "src/**/*.spec.ts"] }
      : {}),
  }),
});
function fixture(extra = []) {
  return {
    files: [
      file("apps/ui/src/main.tsx"),
      file("apps/ui/src/main.test.ts"),
      file("apps/ui/vitest.config.ts"),
      file("apps/openclaw/src/index.ts"),
      file("apps/openclaw/test/index.test.ts"),
      ...extra,
    ],
    configs: [
      config("ui", { jsx: "react-jsx" }),
      config("openclaw"),
      {
        path: "apps/ui/tsconfig.node.json",
        source: JSON.stringify({
          compilerOptions: { ...profile, rewriteRelativeImportExtensions: true },
          include: ["*.config.ts", "scripts", "test", "src/dev-proxy.ts"],
        }),
      },
      {
        path: "apps/ui/tsconfig.test.json",
        source: JSON.stringify({
          extends: "./tsconfig.json",
          compilerOptions: { types: ["node", "@webgpu/types"], lib: ["ES2024", "DOM", "DOM.Iterable"] },
          include: ["src/**/*.test.ts", "src/**/*.test.tsx", "src/**/*.test.mts", "src/**/*.spec.ts"],
          exclude: [],
        }),
      },
    ],
    baseline: {},
  };
}
function rejects(input, pattern) {
  const result = checkTypeScript(input);
  assert.equal(result.ok, false, result.errors.join("\n"));
  assert.match(result.errors.join("\n"), pattern);
  return result;
}

test("exports the exact historical ceiling, strict profile, and explained UI exception", () => {
  assert.deepEqual(LEGACY_UNSAFE_BASELINE, {
    "apps/openclaw/src/index.test.ts": { typeAssertion: 4 },
    "apps/openclaw/test/bridge.test.ts": { typeAssertion: 3 },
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
  const input = fixture([
    file("apps/ui/vite.config.ts"),
    file("apps/openclaw/rolldown.config.ts"),
    file("apps/openclaw/scripts/generate.ts"),
  ]);
  assert.deepEqual(checkTypeScript(input).errors, []);
});

test("requires compiler configurations and positive source and test coverage", () => {
  const absent = fixture();
  absent.configs = [];
  rejects(absent, /apps\/ui\/tsconfig.json.*missing/);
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
      input.configs[1] = {
        path: "apps/openclaw/tsconfig.json",
        source: JSON.stringify({ compilerOptions: options, include: ["src", "test"] }),
      };
      rejects(input, new RegExp(flag));
    }
  });
}

test("rejects strict subflag overrides and requires NodeNext in every config", () => {
  const weak = fixture();
  weak.configs[1] = config("openclaw", { strictNullChecks: false });
  rejects(weak, /strictNullChecks/);
  const resolution = fixture();
  resolution.configs[1] = config("openclaw", { module: "ESNext", moduleResolution: "Bundler" });
  rejects(resolution, /NodeNext/);
  const ui = fixture();
  ui.configs[0] = config("ui", { module: "ESNext", moduleResolution: "Bundler" });
  rejects(ui, /tsconfig.json.*NodeNext/);
});

test("requires a separate strict NodeNext UI tooling configuration", () => {
  const absent = fixture();
  absent.configs = absent.configs.filter((entry) => !entry.path.endsWith("tsconfig.node.json"));
  rejects(absent, /tsconfig.node.json.*missing/);
  const weak = fixture();
  const node = JSON.parse(weak.configs[2].source);
  node.compilerOptions.noImplicitOverride = false;
  weak.configs[2].source = JSON.stringify(node);
  rejects(weak, /tsconfig.node.json.*noImplicitOverride/);
  node.compilerOptions.noImplicitOverride = true;
  node.compilerOptions.module = "ESNext";
  node.compilerOptions.moduleResolution = "Bundler";
  weak.configs[2].source = JSON.stringify(node);
  rejects(weak, /tsconfig.node.json.*NodeNext/);
  const rewrite = fixture();
  const missingRewrite = JSON.parse(rewrite.configs[2].source);
  delete missingRewrite.compilerOptions.rewriteRelativeImportExtensions;
  rewrite.configs[2].source = JSON.stringify(missingRewrite);
  rejects(rewrite, /rewriteRelativeImportExtensions/);
});

test("requires UI tooling and its Node source in the NodeNext config, not merely the browser config", () => {
  for (const path of ["vite.config.ts", "src/dev-proxy.ts", "scripts/tool.ts", "test/tool.test.ts"]) {
    const input = fixture([file(`apps/ui/${path}`)]);
    input.configs[2] = {
      path: "apps/ui/tsconfig.node.json",
      source: JSON.stringify({
        compilerOptions: { ...profile, rewriteRelativeImportExtensions: true },
        files: ["vitest.config.ts"],
      }),
    };
    rejects(input, new RegExp(`${path.replaceAll(".", "\\.")}.*not included.*tsconfig.node.json`));
  }
  const browser = fixture();
  browser.configs[0] = config("ui", {}, ["src/main.test.ts"]);
  browser.configs[2] = {
    path: "apps/ui/tsconfig.node.json",
    source: JSON.stringify({
      compilerOptions: { ...profile, rewriteRelativeImportExtensions: true },
      include: ["src", "*.config.ts"],
    }),
  };
  rejects(browser, /main.tsx.*not included.*tsconfig.json/);
});

test("requires browser tests in their strict inherited test profile", () => {
  const absent = fixture();
  absent.configs = absent.configs.filter((entry) => !entry.path.endsWith("tsconfig.test.json"));
  rejects(absent, /tsconfig.test.json.*missing/);
  for (const path of ["src/extra.test.ts", "src/extra.test.tsx", "src/extra.test.mts"]) {
    const input = fixture([file(`apps/ui/${path}`)]);
    input.configs[3] = {
      path: "apps/ui/tsconfig.test.json",
      source: JSON.stringify({ extends: "./tsconfig.json", files: ["src/main.test.ts"], include: [], exclude: [] }),
    };
    rejects(input, new RegExp(`${path.replaceAll(".", "\\.")}.*not included.*tsconfig.test.json`));
  }
  for (const flag of [...REQUIRED_COMPILER_FLAGS, "strictNullChecks"]) {
    const input = fixture();
    const testProfile = JSON.parse(input.configs[3].source);
    testProfile.compilerOptions[flag] = false;
    input.configs[3].source = JSON.stringify(testProfile);
    rejects(input, new RegExp(`tsconfig.test.json.*${flag}`));
  }
  const wrongModule = fixture();
  const testProfile = JSON.parse(wrongModule.configs[3].source);
  testProfile.compilerOptions.module = "CommonJS";
  wrongModule.configs[3].source = JSON.stringify(testProfile);
  rejects(wrongModule, /tsconfig.test.json.*NodeNext/);
});

test("keeps production browser roots source-only even when the test profile includes tests", () => {
  const input = fixture();
  const browser = JSON.parse(input.configs[0].source);
  browser.exclude = [];
  input.configs[0].source = JSON.stringify(browser);
  rejects(input, /main.test.ts.*production.*tsconfig.json.*test profile/);
});

test("requires the browser test profile to provide Node types and ES2024 plus DOM libraries", () => {
  assert.deepEqual(checkTypeScript(fixture()).errors, []);
  for (const [options, pattern] of [
    [{ types: ["@webgpu/types"] }, /Node types/],
    [{ lib: ["ES2024"] }, /DOM/],
    [{ lib: ["ES2023", "DOM", "DOM.Iterable"] }, /ES2024/],
  ]) {
    const input = fixture();
    const testProfile = JSON.parse(input.configs[3].source);
    Object.assign(testProfile.compilerOptions, options);
    input.configs[3].source = JSON.stringify(testProfile);
    rejects(input, pattern);
  }
});

test("rejects omitted source, test, and config script files using compiler inclusion semantics", () => {
  for (const path of ["src/extra.ts", "test/extra.test.ts", "scripts/tool.ts", "rolldown.config.ts"]) {
    const input = fixture([file(`apps/openclaw/${path}`)]);
    input.configs[1] = {
      path: "apps/openclaw/tsconfig.json",
      source: JSON.stringify({ compilerOptions: profile, files: ["src/index.ts", "test/index.test.ts"] }),
    };
    rejects(input, new RegExp(path.replaceAll(".", "\\.")));
  }
  const excluded = fixture([file("apps/openclaw/src/hidden.ts")]);
  excluded.configs[1] = {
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
  input.configs[1] = {
    path: "apps/openclaw/tsconfig.json",
    source: '{ "extends": "../../tsconfig.base.json", "include": ["src", "test"] }',
  };
  assert.deepEqual(checkTypeScript(input).errors, []);
});

test("reports malformed compiler configurations", () => {
  const input = fixture();
  input.configs[1].source = "{ broken";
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
    const path = "apps/ui/src/unsafe.ts";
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
  assert.deepEqual(checkTypeScript(fixture([file("apps/ui/src/safe.ts", source)])).errors, []);
});

test("checks TSX and declaration files, including test files", () => {
  for (const path of [
    "apps/ui/src/widget.tsx",
    "apps/ui/src/widget.test.ts",
    "apps/ui/src/widget.d.ts",
    "apps/ui/vendor/new.ts",
  ]) {
    rejects(fixture([file(path, "export type Unsafe = any;")]), /any/);
  }
});

test("excludes only locked vendor files and the exact generated route tree", () => {
  const input = fixture([
    file("apps/openclaw/vendor/aclp-sdk.d.mts", "export type Vendor = any;"),
    file("apps/ui/src/routeTree.gen.ts", "export const route = value!;"),
  ]);
  assert.deepEqual(checkTypeScript(input).errors, []);
  rejects(fixture([file("apps/ui/src/nested/routeTree.gen.ts", "value!;")]), /nonNull/);
  rejects(fixture([file("apps/other/vendor/authored.ts", "let value: any;")]), /any/);
});

test("accepts only exact per-file historical counts", () => {
  const path = "apps/openclaw/src/index.test.ts";
  const input = fixture([file(path, "value as A; value as B; value as C; value as D;")]);
  input.baseline = { [path]: { typeAssertion: 4 } };
  assert.deepEqual(checkTypeScript(input).errors, []);
  input.files.at(-1).source += "value as E;";
  rejects(input, /typeAssertion.*5.*4/);
  input.files.at(-1).source = "value as A;";
  rejects(input, /stale.*typeAssertion.*1.*4/);
  input.baseline = { [path]: { typeAssertion: 1 } };
  assert.deepEqual(checkTypeScript(input).errors, []);
});

test("refuses stale, relocated, enlarged, zero, and unrecognized baseline entries", () => {
  const path = "apps/openclaw/src/index.test.ts";
  for (const baseline of [
    { [path]: { typeAssertion: 4 } },
    { "apps/ui/src/main.tsx": { any: 1 } },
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
    rejects(fixture([file("apps/ui/src/importer.ts", source), file("apps/ui/src/other.ts")]), /explicit.*\.ts/);
  });
}

test("accepts explicit TS/TSX, actual JavaScript, assets, package imports, and declared vendor mjs", () => {
  const input = fixture([
    file(
      "apps/ui/src/importer.ts",
      `
      import "./other.ts";
      export * from "./view.tsx";
      const dynamic = import("./actual.js");
      import "./style.css";
      import "package/subpath";
      import "node:fs";
      import sdk from "../../openclaw/vendor/aclp-sdk.mjs";
    `,
    ),
    file("apps/ui/src/other.ts"),
    file("apps/ui/src/view.tsx"),
    file("apps/ui/src/actual.js"),
    file("apps/ui/src/style.css", "body {}"),
    file("apps/openclaw/vendor/aclp-sdk.d.mts", "export default function sdk(): void;"),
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
  assert.deepEqual(checkTypeScript(fixture([file("apps/ui/src/importer.ts", source)])).errors, []);
});

test("rejects missing relative targets, including fabricated JS exceptions", () => {
  rejects(fixture([file("apps/ui/src/importer.ts", 'import "./missing.js";')]), /missing.js.*does not exist/);
  rejects(fixture([file("apps/ui/src/importer.ts", 'import "./missing.ts";')]), /missing.ts.*does not exist/);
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
    omitted.configs[1] = {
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

test("permits implementation imports only within the owning UI feature or graph module", () => {
  const input = fixture([
    file("apps/ui/src/features/alpha/index.ts", 'export * from "./internal.ts";'),
    file("apps/ui/src/features/alpha/internal.ts", 'import "../../graph/index.ts";'),
    file("apps/ui/src/features/beta/index.ts"),
    file("apps/ui/src/features/beta/internal.ts"),
    file("apps/ui/src/graph/index.ts", 'export * from "./payload.ts";'),
    file("apps/ui/src/graph/payload.ts"),
    file("apps/ui/src/routes/feature.ts", 'import "../features/alpha/index.ts";'),
  ]);
  assert.deepEqual(checkTypeScript(input).errors, []);
  for (const [path, source] of [
    ["apps/ui/src/features/alpha/consumer.ts", 'import "../beta/internal.ts";'],
    ["apps/ui/src/features/alpha/consumer.mts", 'export * from "../beta/internal.ts";'],
    ["apps/ui/src/routes/consumer.ts", 'import "../features/alpha/internal.ts";'],
    ["apps/ui/src/features/alpha/consumer.ts", 'type Payload = import("../../graph/payload.ts").Payload;'],
    ["apps/ui/src/features/alpha/consumer.ts", 'const module = import("../../graph/payload.ts");'],
    ["apps/ui/src/graph/consumer.ts", 'import "../features/beta/internal.ts";'],
  ]) {
    rejects({ ...input, files: [...input.files, file(path, source)] }, /FE-WEB-003.*public.*index/);
  }
});

const manifest = (name, exports, path = `node_modules/${name}/package.json`) =>
  file(path, JSON.stringify({ name, exports }));

test("accepts package roots and intentional exported subpaths, not implementation paths", () => {
  const manifests = [
    manifest("@design/ui", {
      ".": "./src/index.ts",
      "./theme-boot": "./src/theme.ts",
      "./index.css": "./src/index.css",
    }),
    manifest("react-dom", { ".": { import: "./index.js" }, "./client": { import: "./client.js" } }),
  ];
  const input = fixture([
    file(
      "apps/ui/src/packages.ts",
      'import "@design/ui"; import "@design/ui/theme-boot"; import "@design/ui/index.css"; import "react-dom/client";',
    ),
  ]);
  assert.deepEqual(checkTypeScript({ ...input, manifests }).errors, []);
  for (const specifier of ["@design/ui/src/index.ts", "@design/ui/src/theme.ts", "react-dom/internal.js"]) {
    rejects(
      { ...fixture([file("apps/ui/src/packages.ts", `import "${specifier}";`)]), manifests },
      /FE-WEB-003.*not exported/,
    );
  }
});

test("honors conditional, wildcard, and blocked package export contracts", () => {
  const manifests = [
    manifest("contracts", {
      "./public/*": { types: "./types/*.d.ts", import: "./src/*.js" },
      "./public/private/*": null,
      "./disabled": { import: null, default: null },
    }),
    manifest("root-only", "./index.js"),
  ];
  assert.deepEqual(
    checkTypeScript({
      ...fixture([file("apps/ui/src/packages.ts", 'import "contracts/public/widget"; import "root-only";')]),
      manifests,
    }).errors,
    [],
  );
  for (const specifier of ["contracts", "contracts/public/private/secret", "contracts/disabled", "root-only/deep"]) {
    rejects(
      { ...fixture([file("apps/ui/src/packages.ts", `export * from "${specifier}";`)]), manifests },
      /FE-WEB-003.*not exported/,
    );
  }
});

test("rejects relative imports bypassing a workspace package export boundary", () => {
  const manifests = [manifest("@design/ui", { ".": "./src/index.ts" }, "vendor/ui/package.json")];
  const files = [file("vendor/ui/src/index.ts"), file("vendor/ui/src/internal.ts")];
  assert.deepEqual(
    checkTypeScript({
      ...fixture([...files, file("apps/ui/src/packages.ts", 'import "../../../vendor/ui/src/index.ts";')]),
      manifests,
    }).errors,
    [],
  );
  rejects(
    {
      ...fixture([...files, file("apps/ui/src/packages.ts", 'import "../../../vendor/ui/src/internal.ts";')]),
      manifests,
    },
    /FE-WEB-003.*package.*public/,
  );
});

test("requires Effect Schema and rejects alternative schema-library imports throughout authored code", () => {
  assert.deepEqual(SCHEMA_LIBRARY_ALLOWLIST, []);
  assert.deepEqual(
    checkTypeScript(
      fixture([file("apps/ui/src/schema.ts", 'import { Schema } from "effect"; import * as S from "effect/Schema";')]),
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
    rejects(fixture([file("apps/ui/src/schema.test.mts", `import "${specifier}";`)]), /GEN-TS-001.*Effect Schema/);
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
  const imports = [{ path: "apps/ui/source.config.ts", imports: ["zod/v4"] }];
  const allowance = [{ path: "apps/ui/source.config.ts", reason: "Framework config requires Zod." }];
  assert.deepEqual(checkSchemaLibraryImports(imports, allowance), []);
  for (const entries of [
    [{ path: "apps/ui/source.config.ts", reason: "" }],
    [{ path: "apps/ui/source.config.ts", reason: "   " }],
    [{ path: "apps/ui/*.ts", reason: "Framework requires Zod." }],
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
    checkSchemaLibraryImports([{ path: "apps/ui/another.ts", imports: ["zod"] }], allowance).join("\n"),
    /another.ts.*GEN-TS-001/,
  );
});

test("does not turn null package exports into root allowances", () => {
  rejects(
    {
      ...fixture([file("apps/ui/src/packages.ts", 'import "private-package";')]),
      manifests: [manifest("private-package", null)],
    },
    /FE-WEB-003.*not exported/,
  );
});

test("relative workspace paths cannot bypass a more-specific blocked export", () => {
  const manifests = [
    manifest(
      "contracts",
      {
        "./public/*": "./src/*.ts",
        "./public/private/*": null,
      },
      "vendor/contracts/package.json",
    ),
  ];
  rejects(
    {
      ...fixture([
        file("vendor/contracts/src/private/secret.ts"),
        file("apps/ui/src/packages.ts", 'import "../../../vendor/contracts/src/private/secret.ts";'),
      ]),
      manifests,
    },
    /FE-WEB-003.*package.*public/,
  );
});

test("does not mistake schema-library strings and comments for imports", () => {
  assert.deepEqual(
    checkTypeScript(
      fixture([file("apps/ui/src/schema.ts", 'const name = "zod"; /* import "valibot"; */ // export * from "yup";')]),
    ).errors,
    [],
  );
});
