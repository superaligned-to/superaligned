#!/usr/bin/env node
import { existsSync } from "node:fs";
import { dirname, join } from "node:path";
import { fileURLToPath } from "node:url";
import { parseArgs } from "node:util";
import { createUiServer } from "./serve.mjs";

const USAGE = `usage: memory-ui [--url <memory-server>] [--port <port>]

  --url   BFM server to read from (default: $BFM_URL (or $MEMORY_URL) or http://127.0.0.1:8787)
  --port  local port for the dashboard (default: 8790)

memory-ui is read-only: writes and admin edits go through the bfm CLI and MCP.`;

const argv = process.argv.slice(2);

const { values } = parseArgs({
  args: argv[0] === "--" ? argv.slice(1) : argv,
  options: {
    url: { type: "string" },
    port: { type: "string" },
    help: { type: "boolean", short: "h" },
  },
});

if (values.help) {
  console.log(USAGE);
  process.exit(0);
}

const target = values.url ?? process.env.BFM_URL ?? process.env.MEMORY_URL ?? "http://127.0.0.1:8787";

const port = Number(values.port ?? "8790");

if (!Number.isInteger(port) || port < 1 || port > 65535) {
  console.error(`memory-ui: --port must be an integer from 1 to 65535\n\n${USAGE}`);
  process.exit(2);
}

try {
  new URL(target);
} catch {
  console.error(`memory-ui: --url is not a valid URL: ${target}`);
  process.exit(2);
}

const dist = join(dirname(fileURLToPath(import.meta.url)), "..", "dist");

if (!existsSync(join(dist, "index.html"))) {
  console.error(`memory-ui: no built dashboard at ${dist}; run pnpm --filter memory-ui build first`);
  process.exit(1);
}

const server = createUiServer({ dist, target });

server.on("error", (error) => {
  console.error(`memory-ui: ${error.message}`);
  process.exit(1);
});

server.listen(port, "127.0.0.1", () => {
  console.log(`memory-ui on http://127.0.0.1:${port}, reading ${target}`);
});

const stop = () => {
  server.close(() => process.exit(0));
  server.closeAllConnections();
};

process.on("SIGINT", stop);
process.on("SIGTERM", stop);
