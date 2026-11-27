import assert from "node:assert/strict";
import { createServer, type Server } from "node:http";
import { afterEach, test } from "node:test";
import { type Authority, apiUrlFor, type Caller, createRuntime, denial, type Provider, slice } from "./memory.ts";

const ID = "mem-0123456789abcdef";
const cleanups: (() => Promise<void>)[] = [];

afterEach(async () => {
  for (const f of cleanups.splice(0).reverse()) await f();
});

interface Route {
  readonly status?: number;
  readonly body: unknown;
  readonly delayMs?: number;
}

async function daemon(routes: Record<string, Route>): Promise<{ url: string; seen: string[] }> {
  const seen: string[] = [];
  const server: Server = createServer((req, res) => {
    seen.push(req.url ?? "");
    const hit = routes[(req.url ?? "").split("?")[0] ?? ""];
    const reply = () => {
      res.writeHead(hit?.status ?? (hit ? 200 : 404), { "content-type": "application/json" });
      res.end(JSON.stringify(hit?.body ?? { error: { code: "not_found" } }));
    };
    if (hit?.delayMs) setTimeout(reply, hit.delayMs);
    else reply();
  });
  await new Promise<void>((r) => server.listen(0, "127.0.0.1", r));
  cleanups.push(() => new Promise<void>((r) => server.close(() => r())));
  const addr = server.address();
  return { url: `http://127.0.0.1:${addr && typeof addr === "object" ? addr.port : 0}`, seen };
}

const owner: Authority = { kind: "session", audience: { kind: "owner-private", agentId: "main" } };

function caller(authority: Authority, over: Partial<Caller> = {}): Caller {
  return { authority, assertCurrent: () => {}, ...over };
}

async function open(
  apiUrl: string | undefined,
  authority: Authority = owner,
  over: Partial<Caller> = {},
  timeoutMs = 1500,
  warns: string[] = [],
): Promise<Provider> {
  const { provider } = await createRuntime({ apiUrl, timeoutMs, warn: (m) => warns.push(m) }).open({
    agentId: "main",
    context: caller(authority, over),
  });
  assert.ok(provider);
  return provider;
}

test("the REST endpoint follows the loopback ACLP port and nothing else", () => {
  assert.equal(apiUrlFor("http://127.0.0.1:8788/aclp"), "http://127.0.0.1:8787");
  assert.equal(apiUrlFor("http://localhost:9001/aclp"), "http://localhost:9000");
  assert.equal(apiUrlFor("https://memory.example/aclp"), undefined);
  assert.equal(apiUrlFor("http://10.0.0.5:8788/aclp"), undefined);
  assert.equal(apiUrlFor("not a url"), undefined);
});

test("only operators and the owner-private audience of the same agent may read", () => {
  assert.equal(denial({ kind: "operator" }, "main"), undefined);
  assert.equal(denial(owner, "Main "), undefined);
  assert.match(denial({ kind: "host" }, "main") ?? "", /host operations/u);
  assert.match(denial({ kind: "session" }, "main") ?? "", /no owner-private/u);
  assert.match(
    denial({ kind: "session", audience: { kind: "conversation", agentId: "main" } }, "main") ?? "",
    /no owner-private/u,
  );
  assert.match(
    denial({ kind: "session", audience: { kind: "owner-private", agentId: "other" } }, "main") ?? "",
    /another agent/u,
  );
});

test("search maps ranked memories to hits with provider-scoped references and citations", async () => {
  const d = await daemon({
    "/v1/graphs/default/search/lexical": {
      body: { hits: [{ score: 1, node: { id: ID, content: "deploy with make ship" } }, { node: { id: 5 } }] },
    },
  });
  const p = await open(d.url);
  const out = await p.search({ query: " how to deploy ", maxResults: 3 });
  assert.deepEqual(out.hits, [
    {
      reference: { providerId: "memory", id: ID },
      excerpt: "deploy with make ship",
      source: "memory",
      citations: [{ label: `memory:${ID}`, reference: { providerId: "memory", id: ID } }],
    },
  ]);
  assert.equal(out.coverage, "complete");
  assert.equal(out.warning, undefined);
  assert.deepEqual(d.seen, ["/v1/graphs/default/search/lexical"]);
  assert.match((await p.search({ query: "x", minScore: 0.5 })).warning ?? "", /minScore/u);
  assert.deepEqual(await p.search({ query: "  " }), { hits: [], coverage: "complete" });
});

test("a caller without read authority gets no hits, a warning and no request", async () => {
  const d = await daemon({
    "/v1/graphs/default/search/lexical": { body: { hits: [{ score: 1, node: { id: ID, content: "secret" } }] } },
  });
  for (const a of [{ kind: "host" } as const, { kind: "session" } as const]) {
    const p = await open(d.url, a);
    const out = await p.search({ query: "q" });
    assert.deepEqual(out.hits, []);
    assert.match(out.warning ?? "", /not searched/u);
    await assert.rejects(p.get({ reference: { providerId: "memory", id: ID } }), /access denied/u);
  }
  assert.deepEqual(d.seen, []);
});

test("get returns bounded lines, not_found for foreign, revisioned or malformed references", async () => {
  const d = await daemon({
    [`/v1/graphs/default/nodes/${ID}`]: { body: { id: ID, content: "l1\nl2\nl3", properties: {} } },
    "/v1/graphs/default/nodes/mem-ffff": { status: 404, body: { error: {} } },
  });
  const p = await open(d.url);
  const ref = { providerId: "memory", id: ID };
  assert.deepEqual(await p.get({ reference: ref, from: 2, lines: 1 }), {
    status: "ok",
    reference: ref,
    citations: [{ label: `memory:${ID}`, reference: ref }],
    text: "l2",
    from: 2,
    lines: 1,
    truncated: true,
    nextFrom: 3,
  });
  assert.deepEqual(await p.get({ reference: { ...ref, revision: "2" } }), { status: "not_found" });
  assert.deepEqual(await p.get({ reference: { providerId: "other", id: ID } }), { status: "not_found" });
  assert.deepEqual(await p.get({ reference: { providerId: "memory", id: "../x" } }), { status: "not_found" });
  assert.deepEqual(await p.get({ reference: { providerId: "memory", id: "mem-ffff" } }), { status: "not_found" });
  assert.deepEqual(d.seen, [`/v1/graphs/default/nodes/${ID}`, "/v1/graphs/default/nodes/mem-ffff"]);
});

test("health reports ready, then unavailable when the daemon is down or unconfigured", async () => {
  const d = await daemon({ "/v1/health": { body: { ok: true } } });
  assert.equal((await (await open(d.url)).health()).status, "ready");
  const warns: string[] = [];
  const down = await open("http://127.0.0.1:9", owner, {}, 500, warns);
  const h = await down.health();
  assert.equal(h.status, "unavailable");
  assert.equal(JSON.stringify(h).includes("127.0.0.1"), false);
  assert.match(warns.join("\n"), /health check failed/u);
  assert.equal((await (await open(undefined)).health()).status, "unavailable");
});

test("a slow daemon is cut off at the timeout and search rejects instead of hanging", async () => {
  const d = await daemon({ "/v1/graphs/default/search/lexical": { body: { hits: [] }, delayMs: 800 } });
  const p = await open(d.url, owner, {}, 100);
  const start = Date.now();
  await assert.rejects(p.search({ query: "q" }));
  assert.ok(Date.now() - start < 600);
});

test("a lapsed grant aborts before any request is made", async () => {
  const d = await daemon({ "/v1/graphs/default/search/lexical": { body: { hits: [] } } });
  const p = await open(d.url, owner, {
    assertCurrent: () => {
      throw new Error("stale");
    },
  });
  await assert.rejects(p.search({ query: "q" }), /stale/u);
  assert.deepEqual(d.seen, []);
});

test("slice windows lines and points at the next one", () => {
  assert.deepEqual(slice("a\nb\nc", undefined, undefined), { text: "a\nb\nc", from: 1, lines: 3, truncated: false });
  assert.deepEqual(slice("a\nb\nc", 2, 1), { text: "b", from: 2, lines: 1, truncated: true, nextFrom: 3 });
});
