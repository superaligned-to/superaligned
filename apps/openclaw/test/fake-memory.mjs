#!/usr/bin/env node
import { appendFileSync, readFileSync } from "node:fs";
import { join } from "node:path";
import { createContextServer, serveStdio } from "../vendor/aclp-sdk.mjs";

const home = process.env.HOME ?? "";
const opts = JSON.parse(readFileSync(join(home, "fake.json"), "utf8"));
const record = (kind, val) =>
  appendFileSync(join(home, "records.jsonl"), `${JSON.stringify({ kind, pid: process.pid, ...val })}\n`);

record("start", { argv: process.argv.slice(2), env: Object.keys(process.env).sort() });

const server = createContextServer({
  identity: { id: "memory", name: "Memory" },
  versions: ["0.1"],
  profiles: opts.profiles ?? ["events-v1", "changes-v1"],
  limits: { maxFrameBytes: 1048576, maxInflightResolves: 4 },
  drainGraceMs: 2000,
  handlers: {
    async resolve({ request, signal, connection }) {
      record("resolve", { request, grants: connection.grants });
      if (opts.changeInResolve) {
        server.changed({ changeId: `change-${Date.now()}`, sessionId: request.sessionId, invalidated: [] });
      }
      if (opts.hang) {
        await new Promise((resolve) => signal.addEventListener("abort", resolve, { once: true }));
        return [];
      }
      return (opts.items ?? []).map((content, i) => ({ id: `item-${i}`, content, scope: request.scope }));
    },
    async onEvent(event) {
      record("event", { event });
    },
    async onReceipt(receipt) {
      record("receipt", { receipt });
    },
  },
});

await server.serve(serveStdio());
record("exit", {});
