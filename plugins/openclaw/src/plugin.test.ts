import assert from "node:assert/strict";
import { once } from "node:events";
import { readFileSync } from "node:fs";
import { createServer as createHttpServer, type IncomingMessage, type ServerResponse } from "node:http";
import { dirname, resolve } from "node:path";
import { describe, it } from "node:test";
import { fileURLToPath } from "node:url";
import { createServer as createAclpServer } from "@superaligned/aclp";
import {
  createSuperalignedPlugin,
  DEFAULT_ACLP_URL,
  DEFAULT_GRAPH,
  DEFAULT_MODE,
  DEFAULT_RECALL_LIMIT,
  DEFAULT_TIMEOUT_MS,
  DEFAULT_URL,
  default as defaultPlugin,
  type OpenClawHookEventMap,
  type OpenClawMemoryCapability,
  type OpenClawMemoryCorpusSupplement,
  type OpenClawMemoryPromptBuilder,
  type OpenClawPluginApi,
  type OpenClawToolDefinition,
  resolveConfig,
  type SuperalignedPluginConfig,
} from "./index.ts";

interface RecordedHttpCall {
  readonly method: string;
  readonly path: string;
  readonly authorization: string | undefined;
  readonly body: unknown;
}

interface RecordedAclpEvent {
  readonly method: string;
  readonly params: unknown;
  readonly client: string | undefined;
}

interface MockApiHarness {
  readonly api: OpenClawPluginApi;
  readonly hooks: {
    before_prompt_build?: OpenClawHookEventMap["before_prompt_build"];
    agent_end?: OpenClawHookEventMap["agent_end"];
    before_compaction?: OpenClawHookEventMap["before_compaction"];
    session_end?: OpenClawHookEventMap["session_end"];
  };
  readonly tools: Map<string, OpenClawToolDefinition>;
  readonly capabilities: OpenClawMemoryCapability[];
  readonly promptSupplements: OpenClawMemoryPromptBuilder[];
  readonly corpusSupplements: OpenClawMemoryCorpusSupplement[];
  readonly warnings: string[];
}

const createMockApi = (pluginConfig?: SuperalignedPluginConfig): MockApiHarness => {
  const hooks: MockApiHarness["hooks"] = {};
  const tools = new Map<string, OpenClawToolDefinition>();
  const capabilities: OpenClawMemoryCapability[] = [];
  const promptSupplements: OpenClawMemoryPromptBuilder[] = [];
  const corpusSupplements: OpenClawMemoryCorpusSupplement[] = [];
  const warnings: string[] = [];

  const api: OpenClawPluginApi = {
    ...(pluginConfig === undefined ? {} : { pluginConfig }),
    logger: {
      warn: (message: string) => {
        warnings.push(message);
      },
    },
    on(event, handler) {
      if (event === "before_prompt_build") {
        hooks.before_prompt_build = handler as OpenClawHookEventMap["before_prompt_build"];
      } else if (event === "agent_end") {
        hooks.agent_end = handler as OpenClawHookEventMap["agent_end"];
      } else if (event === "before_compaction") {
        hooks.before_compaction = handler as OpenClawHookEventMap["before_compaction"];
      } else if (event === "session_end") {
        hooks.session_end = handler as OpenClawHookEventMap["session_end"];
      }
    },
    registerTool(tool) {
      tools.set(tool.name, tool);
    },
    registerMemoryCapability(capability) {
      capabilities.push(capability);
    },
    registerMemoryPromptSupplement(builder) {
      promptSupplements.push(builder);
    },
    registerMemoryCorpusSupplement(adapter) {
      corpusSupplements.push(adapter);
    },
  };

  return { api, hooks, tools, capabilities, promptSupplements, corpusSupplements, warnings };
};

const readJsonBody = async (req: IncomingMessage): Promise<unknown> => {
  const chunks: Buffer[] = [];
  for await (const chunk of req) {
    chunks.push(typeof chunk === "string" ? Buffer.from(chunk) : chunk);
  }
  if (chunks.length === 0) {
    return undefined;
  }
  return JSON.parse(Buffer.concat(chunks).toString("utf8"));
};

const sendJson = (res: ServerResponse, status: number, payload: unknown): void => {
  const encoded = Buffer.from(JSON.stringify(payload), "utf8");
  res.writeHead(status, {
    "content-type": "application/json",
    "content-length": encoded.byteLength,
  });
  res.end(encoded);
};

const startMockSuperalignedServer = async (options?: { readonly emptyRecall?: boolean }) => {
  const calls: RecordedHttpCall[] = [];
  const server = createHttpServer(async (req, res) => {
    const path = req.url ?? "/";
    const method = req.method ?? "GET";
    const body = await readJsonBody(req);
    calls.push({
      method,
      path,
      authorization: req.headers.authorization,
      body,
    });

    if (method === "GET" && path === "/v1/health") {
      sendJson(res, 200, { ok: true });
      return;
    }

    if (method === "POST" && /^\/v1\/graphs\/[^/]+\/recalls$/.test(path)) {
      const memories = options?.emptyRecall
        ? []
        : [
            { id: "mem-1", content: "Orbit deploys via Coolify on PostgreSQL 18." },
            { id: "mem-2", content: "Use strict TypeScript with zero comments." },
          ];
      sendJson(res, 200, {
        context: memories.map((m) => m.content).join("\n"),
        truncated: false,
        includedMemories: memories.map((m) => ({ id: m.id })),
        omitted: [],
        settings: { limit: 8 },
        memories,
      });
      return;
    }

    if (method === "POST" && /^\/v1\/graphs\/[^/]+\/search\/lexical$/.test(path)) {
      const graph = decodeURIComponent(path.split("/")[3] ?? "default");
      sendJson(res, 200, {
        graph,
        revision: 3,
        hits: [
          {
            id: "node-1",
            type: "fact",
            score: 0.92,
            lexical_rank: 1,
            node: {
              id: "node-1",
              type: "fact",
              properties: { category: "fact" },
              content: "Orbit deploys via Coolify.",
              provenance: {},
            },
          },
        ],
      });
      return;
    }

    if (method === "POST" && /^\/v1\/graphs\/[^/]+\/traverse$/.test(path)) {
      const graph = decodeURIComponent(path.split("/")[3] ?? "default");
      sendJson(res, 200, {
        graph,
        revision: 3,
        as_of: "2026-12-03T00:00:00Z",
        hits: [{ id: "node-2", score: 0.75, hops: 1, via: "about", from: "node-1" }],
        telemetry: {
          deepest_hop: 1,
          exhausted: true,
          nodes_visited: 2,
          edges_walked: 1,
          skipped_by_max_nodes: 0,
          capped_by_max_nodes: 0,
          stopped_by_max_edges: false,
          culled_by_score: [0],
          evicted_by_beam: [0],
        },
      });
      return;
    }

    if (method === "POST" && /^\/v1\/graphs\/[^/]+\/apply$/.test(path)) {
      sendJson(res, 200, {
        revision: 4,
        idempotent_replay: false,
        results: [{ type: "written", id: "mem-4" }],
      });
      return;
    }

    sendJson(res, 404, { error: { code: "not_found", message: `unhandled ${method} ${path}` } });
  });

  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const address = server.address();
  if (address === null || typeof address === "string") {
    throw new Error("expected TCP address");
  }
  const url = `http://127.0.0.1:${address.port}`;
  const close = async (): Promise<void> => {
    await new Promise<void>((resolveClose, rejectClose) => {
      server.close((error) => (error ? rejectClose(error) : resolveClose()));
    });
  };
  return { url, calls, close };
};

const startMockAclpServer = async (token?: string) => {
  const events: RecordedAclpEvent[] = [];
  const waiters: Array<() => void> = [];

  const record = (method: string, params: unknown, client: string | undefined): void => {
    events.push({ method, params, client });
    for (const notify of waiters.splice(0)) {
      notify();
    }
  };

  const server = createAclpServer(
    {
      "input.submitted": {
        handle: (params, context) => {
          record("input.submitted", params, context.client);
        },
      },
      "model.finished": {
        handle: (params, context) => {
          record("model.finished", params, context.client);
        },
      },
      "context.compaction.requested": {
        handle: (params, context) => {
          record("context.compaction.requested", params, context.client);
        },
      },
      "session.ended": {
        handle: (params, context) => {
          record("session.ended", params, context.client);
        },
      },
    },
    token === undefined ? {} : { authorization: `Bearer ${token}` },
  );

  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const address = server.address();
  if (address === null || typeof address === "string") {
    throw new Error("expected TCP address");
  }
  const url = `http://127.0.0.1:${address.port}/aclp`;

  const waitForCount = async (expected: number): Promise<void> => {
    const deadline = Date.now() + 2000;
    while (events.length < expected) {
      const remaining = deadline - Date.now();
      if (remaining <= 0) {
        throw new Error(`timed out waiting for ${expected} ACLP events (got ${events.length})`);
      }
      await new Promise<void>((resolveWait) => {
        const timer = setTimeout(resolveWait, Math.min(remaining, 50));
        waiters.push(() => {
          clearTimeout(timer);
          resolveWait();
        });
      });
    }
  };

  const close = async (): Promise<void> => {
    await new Promise<void>((resolveClose, rejectClose) => {
      server.close((error) => (error ? rejectClose(error) : resolveClose()));
    });
  };
  return { url, events, waitForCount, close };
};

const getClosedPortUrl = async (): Promise<string> => {
  const probe = createHttpServer();
  probe.listen(0, "127.0.0.1");
  await once(probe, "listening");
  const address = probe.address();
  if (address === null || typeof address === "string") {
    throw new Error("expected TCP address");
  }
  const port = address.port;
  await new Promise<void>((resolveClose, rejectClose) => {
    probe.close((error) => (error ? rejectClose(error) : resolveClose()));
  });
  return `http://127.0.0.1:${port}`;
};

describe("openclaw-superaligned config and manifest", () => {
  it("resolves defaults, env fallbacks, explicit overrides, and rejects invalid values", () => {
    assert.deepEqual(resolveConfig(undefined, {}), {
      url: DEFAULT_URL,
      aclpUrl: DEFAULT_ACLP_URL,
      graph: DEFAULT_GRAPH,
      mode: DEFAULT_MODE,
      recallLimit: DEFAULT_RECALL_LIMIT,
      timeoutMs: DEFAULT_TIMEOUT_MS,
    });

    assert.deepEqual(
      resolveConfig(undefined, {
        BFM_URL: "http://127.0.0.1:9787/",
        BFM_ACLP_URL: "http://127.0.0.1:9788/aclp/",
        BFM_GRAPH: "ops",
        BFM_TOKEN: "tok-bfm",
        SUPERALIGNED_OPENCLAW_MODE: "companion",
        SUPERALIGNED_RECALL_LIMIT: "12",
        SUPERALIGNED_TIMEOUT_MS: "2500",
      }),
      {
        url: "http://127.0.0.1:9787",
        aclpUrl: "http://127.0.0.1:9788/aclp",
        graph: "ops",
        token: "tok-bfm",
        mode: "companion",
        recallLimit: 12,
        timeoutMs: 2500,
      },
    );

    assert.deepEqual(
      resolveConfig(
        {
          url: "https://mem.example.com/",
          aclpUrl: "https://aclp.example.com/aclp",
          graph: "team",
          token: "tok-explicit",
          mode: "exclusive",
          recallLimit: 5,
          timeoutMs: 1200,
        },
        {
          SUPERALIGNED_URL: "http://ignored.local:8787",
          SUPERALIGNED_TOKEN: "ignored",
        },
      ),
      {
        url: "https://mem.example.com",
        aclpUrl: "https://aclp.example.com/aclp",
        graph: "team",
        token: "tok-explicit",
        mode: "exclusive",
        recallLimit: 5,
        timeoutMs: 1200,
      },
    );

    assert.throws(() => resolveConfig({ url: "ftp://bad" }, {}), /http or https/);
    assert.throws(() => resolveConfig({ recallLimit: 0 }, {}), /integer between 1 and 50/);
    assert.throws(() => resolveConfig({ timeoutMs: 50 }, {}), /integer between 100 and 60000/);
    assert.throws(() => resolveConfig(undefined, { SUPERALIGNED_OPENCLAW_MODE: "invalid" }), /exclusive/);
  });

  it("ships a valid openclaw.plugin.json manifest and default entry", () => {
    const here = dirname(fileURLToPath(import.meta.url));
    const manifestPath = resolve(here, "..", "openclaw.plugin.json");
    const manifest = JSON.parse(readFileSync(manifestPath, "utf8")) as {
      id: string;
      name: string;
      kind: string;
      configSchema: { properties: Record<string, unknown> };
      contracts: { tools: string[]; conversationAccess: string[] };
    };

    assert.equal(manifest.id, "superaligned");
    assert.equal(manifest.name, "Superaligned Memory");
    assert.equal(manifest.kind, "memory");
    assert.deepEqual(Object.keys(manifest.configSchema.properties).sort(), [
      "aclpUrl",
      "graph",
      "mode",
      "recallLimit",
      "timeoutMs",
      "token",
      "url",
    ]);
    assert.deepEqual(manifest.contracts.tools, [
      "superaligned_recall",
      "superaligned_search",
      "superaligned_traverse",
      "superaligned_apply",
    ]);
    assert.deepEqual(manifest.contracts.conversationAccess, ["read"]);
    assert.equal(defaultPlugin.id, "superaligned");
    assert.equal(defaultPlugin.kind, "memory");
  });
});

describe("openclaw-superaligned dual modes, hooks, and tools", () => {
  it("registers exclusive memory capability and executes recall, hooks, compaction flush, and tools", async () => {
    const token = "secret-token-1";
    const engine = await startMockSuperalignedServer();
    const aclp = await startMockAclpServer(token);

    try {
      const harness = createMockApi({
        url: engine.url,
        aclpUrl: aclp.url,
        graph: "engineering",
        token,
        mode: "exclusive",
        recallLimit: 6,
        timeoutMs: 2000,
      });

      const plugin = createSuperalignedPlugin({ env: {} });
      plugin.register(harness.api);

      assert.equal(harness.capabilities.length, 1);
      assert.equal(harness.promptSupplements.length, 0);
      assert.equal(harness.corpusSupplements.length, 0);

      const capability = harness.capabilities[0];
      assert.ok(capability !== undefined);
      assert.equal(capability.id, "superaligned");
      assert.equal(capability.publicArtifacts.graph, "engineering");
      assert.equal(capability.publicArtifacts.mode, "exclusive");

      const artifacts = await capability.publicArtifacts.listArtifacts();
      assert.equal(artifacts.length, 1);
      assert.equal(artifacts[0]?.uri, `${engine.url}/v1/graphs/engineering`);

      const systemPrompt = await capability.promptBuilder();
      assert.ok(systemPrompt?.includes('graph "engineering"'));

      const queryContext = await capability.promptBuilder({
        query: "How does Orbit deploy?",
        sessionId: "sess-cap",
        workspace: "orbit",
      });
      assert.ok(queryContext?.includes("Coolify"));

      assert.equal(await capability.runtime.health(), true);
      const runtimeRecall = await capability.runtime.recall("Orbit deploy", { sessionId: "sess-cap" });
      assert.equal(runtimeRecall.length, 2);

      const runtimeSearch = (await capability.runtime.search("Orbit")) as { hits: unknown[] };
      assert.equal(runtimeSearch.hits.length, 1);

      const flushPlan = await capability.flushPlanResolver({ sessionId: "sess-plan", reason: "token_limit" });
      assert.equal(flushPlan.shouldFlush, true);
      await flushPlan.execute();

      assert.ok(harness.hooks.before_prompt_build !== undefined);
      const recalled = await harness.hooks.before_prompt_build(
        { prompt: "How does Orbit deploy to production?", sessionId: "sess-1", repo: "orbit" },
        { sessionId: "sess-1" },
      );
      assert.ok(recalled?.prependContext?.includes("Orbit deploys via Coolify on PostgreSQL 18."));

      const skippedFiller = await harness.hooks.before_prompt_build(
        { prompt: "okay thanks", sessionId: "sess-1" },
        { sessionId: "sess-1" },
      );
      assert.equal(skippedFiller, undefined);

      assert.ok(harness.hooks.agent_end !== undefined);
      await harness.hooks.agent_end(
        {
          sessionId: "sess-1",
          prompt: "How does Orbit deploy?",
          response: "Orbit deploys through Coolify.",
          repo: "orbit",
        },
        { sessionId: "sess-1" },
      );

      assert.ok(harness.hooks.before_compaction !== undefined);
      await harness.hooks.before_compaction({ sessionId: "sess-1", trigger: "auto" }, { sessionId: "sess-1" });

      assert.ok(harness.hooks.session_end !== undefined);
      await harness.hooks.session_end({ sessionId: "sess-1", reason: "completed" }, { sessionId: "sess-1" });

      await aclp.waitForCount(5);
      assert.deepEqual(
        aclp.events.map((event) => event.method),
        [
          "context.compaction.requested",
          "input.submitted",
          "model.finished",
          "context.compaction.requested",
          "session.ended",
        ],
      );
      assert.ok(aclp.events[1]?.client?.includes("openclaw-superaligned"));

      assert.deepEqual(
        [...harness.tools.keys()],
        ["superaligned_recall", "superaligned_search", "superaligned_traverse", "superaligned_apply"],
      );
      for (const tool of harness.tools.values()) {
        assert.ok(tool.promptGuidance.length > 0);
      }

      const recallTool = harness.tools.get("superaligned_recall");
      const searchTool = harness.tools.get("superaligned_search");
      const traverseTool = harness.tools.get("superaligned_traverse");
      const applyTool = harness.tools.get("superaligned_apply");
      assert.ok(recallTool && searchTool && traverseTool && applyTool);

      const recallToolRes = (await recallTool.execute(
        { prompt: "Orbit deploy", limit: 3 },
        { sessionId: "sess-1" },
      )) as { memories: unknown[] };
      assert.equal(recallToolRes.memories.length, 2);

      const searchToolRes = (await searchTool.execute({ text: "Coolify", limit: 5 })) as { hits: unknown[] };
      assert.equal(searchToolRes.hits.length, 1);

      const traverseToolRes = (await traverseTool.execute({
        seeds: ["node-1"],
        edgeTypes: ["about"],
        direction: "outgoing",
        maxHops: 2,
      })) as { hits: unknown[] };
      assert.equal(traverseToolRes.hits.length, 1);

      const applyShorthandRes = (await applyTool.execute(
        { content: "Stay on PostgreSQL 18.", category: "decision", entityRef: "project:orbit" },
        { sessionId: "sess-1" },
      )) as { revision: number };
      assert.equal(applyShorthandRes.revision, 4);

      const applyBatchRes = (await applyTool.execute({
        operations: [{ op: "write", content: "Batch fact", category: "fact" }],
        idempotencyKey: "batch-1",
      })) as { revision: number };
      assert.equal(applyBatchRes.revision, 4);

      const authHeaders = engine.calls.map((call) => call.authorization);
      assert.ok(authHeaders.every((header) => header === `Bearer ${token}`));
      assert.ok(engine.calls.some((call) => call.path === "/v1/graphs/engineering/recalls"));
      assert.ok(engine.calls.some((call) => call.path === "/v1/graphs/engineering/search/lexical"));
      assert.ok(engine.calls.some((call) => call.path === "/v1/graphs/engineering/traverse"));
      assert.ok(engine.calls.some((call) => call.path === "/v1/graphs/engineering/apply"));
      assert.equal(harness.warnings.length, 0);
    } finally {
      await aclp.close();
      await engine.close();
    }
  });

  it("registers companion mode supplements alongside memory-core", async () => {
    const engine = await startMockSuperalignedServer();
    const aclp = await startMockAclpServer();

    try {
      const harness = createMockApi({
        url: engine.url,
        aclpUrl: aclp.url,
        graph: "companion_graph",
        mode: "companion",
      });

      createSuperalignedPlugin({ env: {} }).register(harness.api);

      assert.equal(harness.capabilities.length, 0);
      assert.equal(harness.promptSupplements.length, 1);
      assert.equal(harness.corpusSupplements.length, 1);

      const promptSupplement = harness.promptSupplements[0];
      const corpusSupplement = harness.corpusSupplements[0];
      assert.ok(promptSupplement !== undefined && corpusSupplement !== undefined);

      const guidance = await promptSupplement();
      assert.ok(guidance?.includes("companion mode"));

      const hits = await corpusSupplement.search("Orbit deploy", { sessionId: "sess-c", limit: 4 });
      assert.equal(hits.length, 2);
      assert.equal(hits[0]?.source, "superaligned:companion_graph");

      const writeRes = (await corpusSupplement.write("Companion note", {
        category: "fact",
        sessionId: "sess-c",
      })) as { revision: number };
      assert.equal(writeRes.revision, 4);
      assert.equal(harness.tools.size, 4);
    } finally {
      await aclp.close();
      await engine.close();
    }
  });

  it("returns undefined on empty recall and degrades gracefully when servers are unreachable", async () => {
    const emptyEngine = await startMockSuperalignedServer({ emptyRecall: true });
    const deadUrl = await getClosedPortUrl();

    try {
      const emptyHarness = createMockApi({
        url: emptyEngine.url,
        aclpUrl: `${deadUrl}/aclp`,
        graph: "default",
        mode: "exclusive",
        timeoutMs: 300,
      });
      createSuperalignedPlugin({ env: {} }).register(emptyHarness.api);
      const emptyReply = await emptyHarness.hooks.before_prompt_build?.({
        prompt: "Anything stored about nonexistent project?",
        sessionId: "sess-empty",
      });
      assert.equal(emptyReply, undefined);

      const deadHarness = createMockApi({
        url: deadUrl,
        aclpUrl: `${deadUrl}/aclp`,
        graph: "default",
        mode: "exclusive",
        timeoutMs: 300,
      });
      createSuperalignedPlugin({ env: {} }).register(deadHarness.api);

      const recallResult = await deadHarness.hooks.before_prompt_build?.({
        prompt: "What database does Orbit use?",
        sessionId: "sess-dead",
      });
      assert.equal(recallResult, undefined);

      await deadHarness.hooks.agent_end?.({
        sessionId: "sess-dead",
        messages: [
          { role: "user", content: [{ type: "text", text: "Hello from dead server test" }] },
          { role: "assistant", content: "Graceful reply" },
        ],
      });
      await deadHarness.hooks.before_compaction?.({ sessionId: "sess-dead", reason: "window_full" });
      await deadHarness.hooks.session_end?.({ sessionId: "sess-dead", reason: "closed" });

      const capability = deadHarness.capabilities[0];
      assert.ok(capability !== undefined);
      assert.equal(await capability.runtime.health(), false);
      assert.ok(deadHarness.warnings.length > 0);
    } finally {
      await emptyEngine.close();
    }
  });
});
