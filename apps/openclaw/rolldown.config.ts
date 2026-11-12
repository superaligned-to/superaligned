import { defineConfig, type InputOptions, type OutputOptions } from "rolldown";

export const input: InputOptions = {
  platform: "node",
  input: { index: "src/index.ts" },
};

export const output: OutputOptions = {
  dir: "../../crates/bfm-cli/assets/openclaw",
  format: "esm",
  entryFileNames: "[name].mjs",
  banner:
    "// BFM OpenClaw plugin, built by apps/openclaw (pnpm --filter @superaligned-to/bfm-openclaw build); do not edit",
  codeSplitting: false,
};

export default defineConfig({ ...input, output });
