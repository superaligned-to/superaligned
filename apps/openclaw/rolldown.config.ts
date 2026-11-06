import { defineConfig, type InputOptions, type OutputOptions } from "rolldown";

export const input: InputOptions = {
  platform: "node",
  input: { index: "src/index.ts" },
};

export const output: OutputOptions = {
  dir: "../../crates/memory-cli/assets/openclaw",
  format: "esm",
  entryFileNames: "[name].mjs",
  banner:
    "// memory OpenClaw plugin, built by apps/openclaw (pnpm --filter @superaligned-to/memory-openclaw build); do not edit",
  codeSplitting: false,
};

export default defineConfig({ ...input, output });
