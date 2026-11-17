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
import type { Authority, ProviderRuntime } from "../src/memory.ts";

const bin = process.env.BFM_BIN ?? fileURLToPath(new URL("../../../target/debug/bfm", import.meta.url));
const db = process.env.BFM_LIVE_DATABASE_URL ?? process.env.BFM_TEST_DATABASE_URL;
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

test("a real memory daemon answers hooks over ACLP and search over REST", {
  skip: (!existsSync(bin) && `no memory binary at ${bin}`) || (db === undefined && "set BFM_LIVE_DATABASE_URL"),
}, async () => {
  const home = mkdtempSync(join(tmpdir(), "nm-openclaw-bridge-"));
  const [port, aclp] = [await freePort(), await freePort()];
  const cfg = join(home, "config.toml");
  writeFileSync(
    cfg,
    [
      `data_dir = ${JSON.stringify(join(home, "data"))}`,
      'storage_driver = "postgres"',
      `database_url = ${JSON.stringify(`${db}${db?.includes("?") ? "&" : "?"}schema=live_openclaw_${process.pid}`)}`,
      'embedding_driver = "none"',
      'listen_address = "127.0.0.1"',
      `listen_port = ${port}`,
      `aclp_listen_port = ${aclp}`,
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
  let runtime: ProviderRuntime | undefined;
  const api: PluginApi = {
    pluginConfig: { aclpUrl: `http://127.0.0.1:${aclp}/aclp`, apiUrl: `http://127.0.0.1:${port}`, timeoutMs: 8000 },
    logger: { info: () => {}, warn: (m) => warns.push(m) },
    registerMemoryCapability: (c) => {
      runtime = c.providerRuntime;
    },
    registerService: (s) => {
      svc = s;
    },
    on: (name: string, fn: unknown) => {
      hooks.set(name, fn);
    },
  };
  try {
    assert.ok(await up(port), "bfm serve did not start");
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
    const owner: Authority = { kind: "session", audience: { kind: "owner-private", agentId: "main" } };
    const opened = await runtime?.open({ agentId: "main", context: { authority: owner, assertCurrent: () => {} } });
    assert.ok(opened?.provider, opened?.error ?? "no provider");
    const found = await opened.provider.search({ query: "amber renderer", maxResults: 3 });
    assert.equal(found.hits[0]?.excerpt, MEMORY, warns.join("\n"));
    const id = found.hits[0]?.reference.id ?? "";
    const got = await opened.provider.get({ reference: { providerId: "memory", id } });
    assert.equal(got.status === "ok" ? got.text : got.status, MEMORY);
    assert.equal((await opened.provider.health()).status, "ready");
    const denied = await runtime?.open({
      agentId: "main",
      context: { authority: { kind: "host" }, assertCurrent: () => {} },
    });
    assert.deepEqual((await denied?.provider?.search({ query: "amber renderer" }))?.hits, []);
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
