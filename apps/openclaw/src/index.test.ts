import assert from "node:assert/strict";
import { mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { after, afterEach, before, test } from "node:test";
import { setTimeout as delay } from "node:timers/promises";
import { fileURLToPath } from "node:url";
import {
  type AgentEndEvent,
  config,
  type HookCtx,
  hash,
  incognito,
  lastUserText,
  type PluginApi,
  type PromptEvent,
  register,
  type SessionEndEvent,
} from "./index.ts";

const FAKE = fileURLToPath(new URL("../test/fake-memory.mjs", import.meta.url));

interface Rec {
  readonly kind: string;
  readonly pid: number;
  readonly argv?: readonly string[];
  readonly env?: readonly string[];
  readonly request?: {
    readonly sessionId: string;
    readonly causeEventIds: readonly string[];
    readonly input: { readonly currentTask?: string };
    readonly scope: { readonly kind: string; readonly id: string };
  };
  readonly event?: {
    readonly type: string;
    readonly eventId: string;
    readonly data: { readonly messageText?: string };
  };
  readonly receipt?: { readonly outcome: string };
}

type PromptFn = (e: PromptEvent, c: HookCtx) => Promise<{ prependContext: string } | undefined>;
type EndFn = (e: AgentEndEvent, c: HookCtx) => Promise<void>;
type SessionFn = (e: SessionEndEvent, c: HookCtx) => Promise<void>;

interface Plugin {
  readonly warns: string[];
  readonly caps: unknown[];
  readonly start: () => Promise<void>;
  readonly stop: () => Promise<void>;
  readonly prompt: PromptFn;
  readonly end: EndFn;
  readonly sessionEnd: SessionFn;
}

let home = "";
let prevHome: string | undefined;
let cur: Plugin | undefined;

before(() => {
  prevHome = process.env.HOME;
});

afterEach(async () => {
  await cur?.stop();
  cur = undefined;
});

after(() => {
  process.env.HOME = prevHome;
});

function setup(opts: Record<string, unknown>, cfg: Record<string, unknown> = {}): Plugin {
  home = mkdtempSync(join(tmpdir(), "nm-openclaw-"));
  writeFileSync(join(home, "fake.json"), JSON.stringify(opts));
  writeFileSync(join(home, "records.jsonl"), "");
  process.env.HOME = home;
  const warns: string[] = [];
  const caps: unknown[] = [];
  const hooks = new Map<string, unknown>();
  let svc: { start: () => Promise<void>; stop: () => Promise<void> } | undefined;
  const api: PluginApi = {
    pluginConfig: { bin: FAKE, namespace: "team", timeoutMs: 1500, ...cfg },
    logger: { info: () => {}, warn: (m) => warns.push(m) },
    registerMemoryCapability: (c) => caps.push(c),
    registerService: (s) => {
      svc = s;
    },
    on: (name: string, fn: unknown) => {
      hooks.set(name, fn);
    },
  };
  register(api);
  assert.ok(svc);
  const s = svc;
  cur = {
    warns,
    caps,
    start: () => s.start(),
    stop: () => s.stop(),
    prompt: hooks.get("before_prompt_build") as PromptFn,
    end: hooks.get("agent_end") as EndFn,
    sessionEnd: hooks.get("session_end") as SessionFn,
  };
  return cur;
}

function records(): Rec[] {
  return readFileSync(join(home, "records.jsonl"), "utf8")
    .split("\n")
    .filter(Boolean)
    .map((l) => JSON.parse(l) as Rec);
}

async function waitFor(kind: string, n = 1): Promise<void> {
  for (let i = 0; i < 100 && records().filter((r) => r.kind === kind).length < n; i++) await delay(20);
}

async function settle(p: Plugin): Promise<Rec[]> {
  await p.stop();
  for (let i = 0; i < 50 && !records().some((r) => r.kind === "exit"); i++) await delay(20);
  const out = records();
  rmSync(home, { recursive: true, force: true });
  return out;
}

const ctx: HookCtx = { sessionKey: "agent:main:main", sessionId: "s1" };

test("config falls back to defaults and caps the timeout under the hook budget", () => {
  assert.deepEqual(config(undefined), { bin: "memory", namespace: "default", maxItems: 8, timeoutMs: 8000 });
  assert.equal(config({ timeoutMs: 60000 }).timeoutMs, 9000);
  assert.equal(config({ bin: " ", maxItems: -1 }).bin, "memory");
});

test("incognito keys follow the gateway's session key shape", () => {
  assert.equal(incognito("agent:main:dashboard:incognito-abc"), true);
  assert.equal(incognito("Agent:Main:Subagent:Incognito-X"), true);
  assert.equal(incognito("agent:main:main"), false);
  assert.equal(incognito(undefined), false);
});

test("lastUserText reads the latest user message, string or text blocks", () => {
  const msgs = [
    { role: "user", content: "first" },
    { role: "assistant", content: "reply" },
    { role: "user", content: [{ type: "image" }, { type: "text", text: "second" }] },
    { role: "assistant", content: "done" },
  ];
  assert.equal(lastUserText(msgs), "second");
  assert.equal(lastUserText([{ role: "assistant", content: "x" }]), undefined);
});

test("before_prompt_build resolves once and returns prependContext; agent_end then feeds the next resolve", async () => {
  const p = setup({ items: ["deploy with make ship"] });
  assert.deepEqual(p.caps, [{}]);
  await p.start();
  const res = await p.prompt({ prompt: "history...\nhow do we deploy?", currentUserMessage: "how do we deploy?" }, ctx);
  assert.deepEqual(res, { prependContext: "<memory-context>\ndeploy with make ship\n</memory-context>" });
  await p.end(
    {
      runId: "r1",
      success: true,
      messages: [
        { role: "user", content: "how do we deploy?" },
        { role: "assistant", content: "ok" },
      ],
    },
    ctx,
  );
  await p.prompt({ prompt: "next" }, ctx);
  await waitFor("receipt", 2);
  const recs = await settle(p);
  const starts = recs.filter((r) => r.kind === "start");
  assert.equal(starts.length, 1);
  assert.deepEqual(starts[0]?.argv, ["aclp", "serve"]);
  assert.deepEqual(
    starts[0]?.env?.filter((k) => !k.startsWith("__CF")),
    ["HOME", "PATH"],
  );
  const resolves = recs.filter((r) => r.kind === "resolve").map((r) => r.request);
  assert.equal(resolves.length, 2);
  assert.equal(resolves[0]?.input.currentTask, "how do we deploy?");
  assert.deepEqual(resolves[0]?.scope, { kind: "project", id: "team" });
  assert.equal(resolves[0]?.sessionId, "s1");
  const events = recs.filter((r) => r.kind === "event").map((r) => r.event);
  assert.equal(events.length, 1);
  assert.equal(events[0]?.type, "message.received");
  assert.equal(events[0]?.data.messageText, "how do we deploy?");
  assert.equal(events[0]?.eventId, hash("message.received", "s1", "r1"));
  assert.deepEqual(resolves[1]?.causeEventIds, [events[0]?.eventId]);
  assert.equal(resolves[1]?.input.currentTask, "next");
  const outcomes = recs.filter((r) => r.kind === "receipt").map((r) => r.receipt?.outcome);
  assert.deepEqual(outcomes, ["unknown", "unknown"]);
  assert.deepEqual(p.warns, []);
});

test("an empty result returns undefined", async () => {
  const p = setup({ items: [] });
  assert.equal(await p.prompt({ prompt: "anything" }, ctx), undefined);
  await settle(p);
});

test("a resolve past the deadline returns undefined and is receipted aborted", async () => {
  const p = setup({ hang: true }, { timeoutMs: 300 });
  const t0 = Date.now();
  assert.equal(await p.prompt({ prompt: "slow" }, ctx), undefined);
  assert.ok(Date.now() - t0 < 2500);
  await waitFor("receipt");
  const recs = await settle(p);
  assert.deepEqual(
    recs.filter((r) => r.kind === "receipt").map((r) => r.receipt?.outcome),
    ["aborted"],
  );
});

test("context/changed during a resolve drops its items", async () => {
  const p = setup({ items: ["stale"], changeInResolve: true });
  assert.equal(await p.prompt({ prompt: "q" }, ctx), undefined);
  await waitFor("receipt");
  const recs = await settle(p);
  assert.equal(recs.filter((r) => r.kind === "resolve").length, 1);
  assert.deepEqual(
    recs.filter((r) => r.kind === "receipt").map((r) => r.receipt?.outcome),
    ["aborted"],
  );
});

test("incognito sessions are skipped entirely", async () => {
  const p = setup({ items: ["x"] });
  const inc: HookCtx = { sessionKey: "agent:main:dashboard:incognito-1", sessionId: "s9" };
  assert.equal(await p.prompt({ prompt: "secret" }, inc), undefined);
  await p.end({ success: true, messages: [{ role: "user", content: "secret" }] }, inc);
  await p.sessionEnd({ sessionId: "s9", reason: "new" }, inc);
  const recs = await settle(p);
  assert.deepEqual(
    recs.filter((r) => r.kind !== "start" && r.kind !== "exit"),
    [],
  );
});

test("session_end sends session.ended except on compaction, which sends nothing and logs nothing", async () => {
  const p = setup({ items: [] });
  await p.prompt({ prompt: "q" }, ctx);
  await p.sessionEnd({ sessionId: "s1", reason: "compaction" }, ctx);
  await p.prompt({ prompt: "after compaction" }, ctx);
  await delay(100);
  const mid = records();
  assert.equal(mid.filter((r) => r.kind === "event").length, 0);
  assert.equal(mid.filter((r) => r.kind === "resolve").length, 2);
  await p.sessionEnd({ sessionId: "s1", reason: "reset" }, ctx);
  const recs = await settle(p);
  assert.deepEqual(
    recs.filter((r) => r.kind === "event").map((r) => r.event?.type),
    ["session.ended"],
  );
  assert.deepEqual(p.warns, []);
});

test("a server without events-v1 gets resolves but no events, and no errors", async () => {
  const p = setup({ items: ["m"], profiles: [] });
  assert.ok(await p.prompt({ prompt: "q" }, ctx));
  await p.end({ success: true, messages: [{ role: "user", content: "q" }] }, ctx);
  await p.sessionEnd({ sessionId: "s1", reason: "new" }, ctx);
  const recs = await settle(p);
  assert.equal(recs.filter((r) => r.kind === "event").length, 0);
  assert.deepEqual(p.warns, []);
});

test("stop ends the bridge process and later hooks do nothing", async () => {
  const p = setup({ items: ["m"] });
  await p.start();
  await p.stop();
  assert.equal(await p.prompt({ prompt: "q" }, ctx), undefined);
  const recs = await settle(p);
  assert.ok(recs.some((r) => r.kind === "exit"));
  assert.equal(recs.filter((r) => r.kind === "start").length, 1);
});

test("a missing binary logs once per retry window and never throws", async () => {
  const p = setup({}, { bin: "/nonexistent/memory" });
  assert.equal(await p.prompt({ prompt: "q" }, ctx), undefined);
  assert.equal(await p.prompt({ prompt: "q" }, ctx), undefined);
  await p.end({ success: true, messages: [{ role: "user", content: "q" }] }, ctx);
  assert.equal(p.warns.length, 1);
  assert.match(p.warns[0] ?? "", /bridge unavailable/);
  await settle(p);
});
