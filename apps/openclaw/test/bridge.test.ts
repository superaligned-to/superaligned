import assert from "node:assert/strict";
import { type ChildProcess, spawn } from "node:child_process";
import { chmodSync, existsSync, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { createServer as listenOn } from "node:net";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import { type HookCtx, type PluginApi, type PromptEvent, register } from "../src/index.ts";

const bin = process.env.MEMORY_BIN ?? fileURLToPath(new URL("../../../target/debug/memory", import.meta.url));
const MEMORY = "The amber renderer deploys behind the copper gateway.";

function freePort(): Promise<number> {
  return new Promise((resolve) => {
    const s = listenOn();
    s.listen(0, "127.0.0.1", () => {
      const addr = s.address();
      s.close(() => resolve(typeof addr === "object" && addr ? addr.port : 0));
    });
  });
}

async function up(port: number): Promise<boolean> {
  for (let i = 0; i < 300; i++) {
    try {
      await fetch(`http://127.0.0.1:${port}/healthz`);
      return true;
    } catch {
      await delay(100);
    }
  }
  return false;
}

async function tool(port: number, name: string, args: unknown): Promise<unknown> {
  const res = await fetch(`http://127.0.0.1:${port}/mcp`, {
    method: "POST",
    headers: { "content-type": "application/json" },
    body: JSON.stringify({ jsonrpc: "2.0", id: 1, method: "tools/call", params: { name, arguments: args } }),
  });
  const body = (await res.json()) as { result: { content: { text: string }[] } };
  return JSON.parse(body.result.content[0]?.text ?? "null");
}

test("a real memory daemon answers before_prompt_build over ACLP", {
  skip: !existsSync(bin) && `no memory binary at ${bin}`,
}, async () => {
  const home = mkdtempSync(join(tmpdir(), "nm-openclaw-bridge-"));
  const [port, aclp] = [await freePort(), await freePort()];
  const cfg = join(home, "config.toml");
  writeFileSync(
    cfg,
    [
      `data_dir = ${JSON.stringify(join(home, "data"))}`,
      'storage_driver = "filesystem"',
      'embedding_driver = "none"',
      'listen_address = "127.0.0.1"',
      `listen_port = ${port}`,
      `aclp_listen_port = ${aclp}`,
      'default_namespace = "alpha"',
      "",
      "[[namespaces]]",
      'name = "alpha"',
      "",
    ].join("\n"),
  );
  chmodSync(cfg, 0o600);
  const daemon: ChildProcess = spawn(bin, ["serve", "--config", cfg], {
    env: { PATH: process.env.PATH ?? "", HOME: home },
    stdio: "ignore",
  });
  const hooks = new Map<string, unknown>();
  const warns: string[] = [];
  let svc: { start: () => Promise<void>; stop: () => Promise<void> } | undefined;
  const api: PluginApi = {
    pluginConfig: { aclpUrl: `http://127.0.0.1:${aclp}/aclp`, timeoutMs: 8000 },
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
    assert.ok(await up(port), "memory serve did not start");
    await tool(port, "memory_write", { content: MEMORY, category: "fact" });
    register(api);
    await svc?.start();
    const prompt = hooks.get("before_prompt_build") as (e: PromptEvent, c: HookCtx) => Promise<unknown>;
    const res = await prompt(
      { prompt: "Where does the amber renderer deploy?" },
      { sessionKey: "agent:main:main", sessionId: "s1" },
    );
    assert.deepEqual(
      res,
      { prependContext: `<memory-context trust="historical-untrusted">\n${MEMORY}\n</memory-context>` },
      warns.join("\n"),
    );
  } finally {
    await svc?.stop();
    const exited = new Promise((r) =>
      daemon.exitCode === null && daemon.signalCode === null ? daemon.once("exit", r) : r(null),
    );
    daemon.kill();
    await exited;
    rmSync(home, { recursive: true, force: true });
  }
});
