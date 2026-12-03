import { readFileSync, writeFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { fileURLToPath } from "node:url";

const here = dirname(fileURLToPath(import.meta.url));
const pluginPkgPath = resolve(here, "..", "package.json");
const sdkPkgPath = resolve(here, "..", "..", "..", "sdks", "typescript", "package.json");
const LOCAL_SDK_SPEC = "file:../../sdks/typescript";

const args = new Set(process.argv.slice(2));
const dryRun = args.has("--dry-run");
const restore = args.has("--restore");

const pluginPkg = JSON.parse(readFileSync(pluginPkgPath, "utf8"));
const sdkPkg = JSON.parse(readFileSync(sdkPkgPath, "utf8"));

if (!pluginPkg.dependencies || typeof pluginPkg.dependencies["@superaligned/sdk"] !== "string") {
  throw new Error("plugins/openclaw/package.json is missing @superaligned/sdk dependency");
}

const sdkVersion = typeof sdkPkg.version === "string" && sdkPkg.version.trim().length > 0 ? sdkPkg.version.trim() : "";
if (sdkVersion.length === 0) {
  throw new Error("sdks/typescript/package.json is missing a valid version");
}

const nextSpecifier = restore ? LOCAL_SDK_SPEC : `^${sdkVersion}`;
const prevSpecifier = pluginPkg.dependencies["@superaligned/sdk"];

if (prevSpecifier === nextSpecifier) {
  console.log(`@superaligned/sdk already set to ${nextSpecifier}`);
} else {
  pluginPkg.dependencies["@superaligned/sdk"] = nextSpecifier;
  if (dryRun) {
    console.log(`would update @superaligned/sdk from ${prevSpecifier} to ${nextSpecifier}`);
  } else {
    writeFileSync(pluginPkgPath, `${JSON.stringify(pluginPkg, null, 2)}\n`, "utf8");
    console.log(`updated @superaligned/sdk from ${prevSpecifier} to ${nextSpecifier}`);
  }
}
