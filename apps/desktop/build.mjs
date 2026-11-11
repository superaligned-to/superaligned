import { execFileSync } from "node:child_process";
import { cpSync, readdirSync, rmSync } from "node:fs";
import { fileURLToPath } from "node:url";

const here = fileURLToPath(new URL(".", import.meta.url));
const root = fileURLToPath(new URL("../../", import.meta.url));

rmSync(`${here}dist`, { recursive: true, force: true });
execFileSync("pnpm", ["exec", "tsc", "-p", "apps/desktop/tsconfig.json", "--noEmit", "false"], {
  cwd: root,
  stdio: "inherit",
});
for (const f of readdirSync(`${here}dist`)) {
  if (f.endsWith(".test.js")) rmSync(`${here}dist/${f}`);
}
cpSync(`${here}public`, `${here}dist`, { recursive: true });
