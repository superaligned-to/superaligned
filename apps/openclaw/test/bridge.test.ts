import assert from "node:assert/strict";
import { existsSync, mkdirSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer, type IncomingMessage, type ServerResponse } from "node:http";
import type { AddressInfo } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { fileURLToPath } from "node:url";
import { type HookCtx, type PluginApi, type PromptEvent, register } from "../src/index.ts";

const bin = process.env.MEMORY_BIN ?? fileURLToPath(new URL("../../../target/debug/memory", import.meta.url));

interface Call {
  readonly name: string;
  readonly args: Record<string, unknown>;
}

function body(req: IncomingMessage): Promise<string> {
  return new Promise((resolve) => {
    let s = "";
    req.on("data", (c: Buffer) => {
      s += c.toString("utf8");
    });
    req.on("end", () => resolve(s));
  });
}

function reply(res: ServerResponse, val: unknown): void {
  res.writeHead(200, { "content-type": "application/json" });
  res.end(
    JSON.stringify({ jsonrpc: "2.0", id: "aclp", result: { content: [{ type: "text", text: JSON.stringify(val) }] } }),
  );
}

test("a real memory aclp serve answers before_prompt_build through a stub memory", {
  skip: !existsSync(bin) && `no memory binary at ${bin}`,
}, async () => {
  const calls: Call[] = [];
  const stub = createServer(async (req, res) => {
    if (req.method !== "POST" || req.url !== "/mcp") {
      res.writeHead(404).end();
      return;
    }
    const rpc = JSON.parse(await body(req)) as { params: { name: string; arguments: Record<string, unknown> } };
    calls.push({ name: rpc.params.name, args: rpc.params.arguments });
    if (rpc.params.name === "recall_run") return reply(res, { includedMemories: [{ id: "m1" }] });
    if (rpc.params.name === "memory_get_many")
      return reply(res, { memories: [{ id: "m1", content: "deploy with make ship" }] });
    return reply(res, { ok: true });
  });
  await new Promise<void>((resolve) => stub.listen(0, "127.0.0.1", resolve));
  const port = (stub.address() as AddressInfo).port;
  const home = mkdtempSync(join(tmpdir(), "nm-openclaw-bridge-"));
  mkdirSync(join(home, ".memory"));
  writeFileSync(
    join(home, ".memory", "harness.json"),
    JSON.stringify({ version: 2, url: `http://127.0.0.1:${port}`, namespace: "team" }),
  );
  const prev = process.env.HOME;
  process.env.HOME = home;
  const hooks = new Map<string, unknown>();
  const warns: string[] = [];
  let svc: { start: () => Promise<void>; stop: () => Promise<void> } | undefined;
  const api: PluginApi = {
    pluginConfig: { bin, namespace: "team", timeoutMs: 8000 },
    logger: { info: () => {}, warn: (m) => warns.push(m) },
    registerMemoryCapability: () => {},
    registerService: (s) => {
      svc = s;
    },
    on: (name: string, fn: unknown) => {
      hooks.set(name, fn);
    },
  };
  try {
    register(api);
    await svc?.start();
    const prompt = hooks.get("before_prompt_build") as (e: PromptEvent, c: HookCtx) => Promise<unknown>;
    const res = await prompt({ prompt: "how do we deploy?" }, { sessionKey: "agent:main:main", sessionId: "s1" });
    assert.deepEqual(
      res,
      { prependContext: "<memory-context>\ndeploy with make ship\n</memory-context>" },
      warns.join("\n"),
    );
    const recall = calls.find((c) => c.name === "recall_run");
    assert.equal(recall?.args.prompt, "how do we deploy?");
    assert.equal(recall?.args.namespace, "team");
  } finally {
    await svc?.stop();
    process.env.HOME = prev;
    await new Promise<void>((resolve) => stub.close(() => resolve()));
    rmSync(home, { recursive: true, force: true });
  }
});
