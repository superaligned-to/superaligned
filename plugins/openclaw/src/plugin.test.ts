import assert from "node:assert/strict";
import { once } from "node:events";
import { readFileSync } from "node:fs";
import { createServer as createHttpServer, type IncomingMessage, type ServerResponse } from "node:http";
import { dirname, resolve } from "node:path";
import { describe, it } from "node:test";
import { fileURLToPath } from "node:url";
import {
  createSuperalignedPlugin,
  DEFAULT_ACLP_URL,
  DEFAULT_ALLOW_DM_IN_GROUPS,
  DEFAULT_FLUSH,
  DEFAULT_FLUSH_PROMPT,
  DEFAULT_FLUSH_SYSTEM_PROMPT,
  DEFAULT_GRAPH,
  DEFAULT_MODE,
  DEFAULT_RECALL_ABSTAIN,
  DEFAULT_RECALL_LIMIT,
  DEFAULT_TIMEOUT_MS,
  DEFAULT_URL,
  default as defaultPlugin,
  type OpenClawHookEventMap,
  type OpenClawMemoryCapability,
  type OpenClawMemoryCorpusSupplement,
  type OpenClawMemoryFlushPlanResolver,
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

interface RecordedHookCapture {
  readonly event: string | null;
  readonly captureOnly: string | null;
  readonly pathname: string;
  readonly authorization: string | undefined;
  readonly body: Record<string, unknown>;
}

interface MockApiHarness {
  readonly api: OpenClawPluginApi;
  readonly hooks: {
    before_prompt_build?: OpenClawHookEventMap["before_prompt_build"];
    after_tool_call?: OpenClawHookEventMap["after_tool_call"];
    llm_output?: OpenClawHookEventMap["llm_output"];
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
      } else if (event === "after_tool_call") {
        hooks.after_tool_call = handler as OpenClawHookEventMap["after_tool_call"];
      } else if (event === "llm_output") {
        hooks.llm_output = handler as OpenClawHookEventMap["llm_output"];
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

const startMockSuperalignedServer = async (options?: {
  readonly emptyRecall?: boolean;
  readonly nodeWorkspaces?: Readonly<Record<string, string>>;
  readonly recallMemories?: readonly Record<string, unknown>[];
}) => {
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
        : (options?.recallMemories ?? [
            { id: "mem-1", content: "Orbit deploys via Coolify on PostgreSQL 18." },
            { id: "mem-2", content: "Use strict TypeScript with zero comments." },
          ]);
      sendJson(res, 200, {
        context: memories.map((m) => String(m.content ?? "")).join("\n"),
        truncated: false,
        includedMemories: memories.map((m) => ({ id: String(m.id ?? "") })),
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

    if (method === "GET" && /^\/v1\/graphs\/[^/]+\/nodes\/[^/]+$/.test(path)) {
      const id = decodeURIComponent(path.split("/")[5] ?? "");
      const workspace = options?.nodeWorkspaces?.[id];
      sendJson(res, 200, {
        id,
        type: "fact",
        properties: {
          category: "fact",
          ...(workspace === undefined ? {} : { workspace }),
        },
        content: id,
        provenance: {},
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

const startMockAclpHookServer = async (expectedToken?: string) => {
  const captures: RecordedHookCapture[] = [];
  const server = createHttpServer(async (req, res) => {
    const parsed = new URL(req.url ?? "/", "http://127.0.0.1");
    const body = (await readJsonBody(req)) as Record<string, unknown>;

    if (expectedToken !== undefined && req.headers.authorization !== `Bearer ${expectedToken}`) {
      sendJson(res, 401, { error: "unauthorized" });
      return;
    }

    if (req.method === "POST" && parsed.pathname === "/aclp/hooks/openclaw") {
      captures.push({
        event: parsed.searchParams.get("event"),
        captureOnly: parsed.searchParams.get("capture_only"),
        pathname: parsed.pathname,
        authorization: req.headers.authorization,
        body: body ?? {},
      });
      sendJson(res, 200, {});
      return;
    }

    sendJson(res, 404, { error: `unexpected ${req.method} ${parsed.pathname}` });
  });

  server.listen(0, "127.0.0.1");
  await once(server, "listening");
  const address = server.address();
  if (address === null || typeof address === "string") {
    throw new Error("expected TCP address");
  }
  const url = `http://127.0.0.1:${address.port}/aclp`;
  const close = async (): Promise<void> => {
    await new Promise<void>((resolveClose, rejectClose) => {
      server.close((error) => (error ? rejectClose(error) : resolveClose()));
    });
  };
  return { url, captures, close };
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

describe("@superaligned/openclaw config and manifest", () => {
  it("resolves defaults, env fallbacks, explicit overrides, and rejects invalid values", () => {
    assert.deepEqual(resolveConfig(undefined, {}), {
      url: DEFAULT_URL,
      aclpUrl: DEFAULT_ACLP_URL,
      graph: DEFAULT_GRAPH,
      allowDmInGroups: DEFAULT_ALLOW_DM_IN_GROUPS,
      mode: DEFAULT_MODE,
      flush: DEFAULT_FLUSH,
      recallLimit: DEFAULT_RECALL_LIMIT,
      recallAbstain: DEFAULT_RECALL_ABSTAIN,
      timeoutMs: DEFAULT_TIMEOUT_MS,
    });

    assert.deepEqual(
      resolveConfig(undefined, {
        BFM_URL: "http://127.0.0.1:9787/",
        BFM_ACLP_URL: "http://127.0.0.1:9788/aclp/",
        BFM_GRAPH: "ops",
        BFM_TOKEN: "tok-bfm",
        SUPERALIGNED_ACLP_TOKEN: "tok-aclp",
        SUPERALIGNED_ALLOW_DM_IN_GROUPS: "true",
        SUPERALIGNED_OPENCLAW_MODE: "companion",
        SUPERALIGNED_OPENCLAW_FLUSH: "off",
        SUPERALIGNED_RECALL_LIMIT: "12",
        SUPERALIGNED_RECALL_ABSTAIN: "false",
        SUPERALIGNED_RECALL_ABSTAIN_FLOOR: "12.5",
        SUPERALIGNED_TIMEOUT_MS: "2500",
      }),
      {
        url: "http://127.0.0.1:9787",
        aclpUrl: "http://127.0.0.1:9788/aclp",
        graph: "ops",
        token: "tok-bfm",
        aclpToken: "tok-aclp",
        allowDmInGroups: true,
        mode: "companion",
        flush: "off",
        recallLimit: 12,
        recallAbstain: false,
        recallAbstainFloor: 12.5,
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
          aclpToken: "tok-aclp-explicit",
          allowDmInGroups: false,
          mode: "exclusive",
          flush: "file",
          recallLimit: 5,
          recallAbstain: true,
          recallAbstainFloor: 0,
          timeoutMs: 1200,
        },
        {
          SUPERALIGNED_URL: "http://ignored.local:8787",
          SUPERALIGNED_TOKEN: "ignored",
          SUPERALIGNED_ALLOW_DM_IN_GROUPS: "true",
          SUPERALIGNED_OPENCLAW_FLUSH: "off",
          SUPERALIGNED_RECALL_ABSTAIN: "false",
          SUPERALIGNED_RECALL_ABSTAIN_FLOOR: "9",
        },
      ),
      {
        url: "https://mem.example.com",
        aclpUrl: "https://aclp.example.com/aclp",
        graph: "team",
        token: "tok-explicit",
        aclpToken: "tok-aclp-explicit",
        allowDmInGroups: false,
        mode: "exclusive",
        flush: "file",
        recallLimit: 5,
        recallAbstain: true,
        recallAbstainFloor: 0,
        timeoutMs: 1200,
      },
    );

    assert.equal(resolveConfig(undefined, { SUPERALIGNED_WORKER_TOKEN: "tok-worker" }).aclpToken, "tok-worker");
    assert.equal(
      resolveConfig(undefined, {
        SUPERALIGNED_ACLP_TOKEN: "tok-aclp-primary",
        SUPERALIGNED_WORKER_TOKEN: "tok-worker-secondary",
      }).aclpToken,
      "tok-aclp-primary",
    );

    assert.throws(() => resolveConfig({ url: "ftp://bad" }, {}), /http or https/);
    assert.throws(() => resolveConfig({ recallLimit: 0 }, {}), /integer between 1 and 50/);
    assert.throws(() => resolveConfig({ timeoutMs: 50 }, {}), /integer between 100 and 60000/);
    assert.throws(() => resolveConfig(undefined, { SUPERALIGNED_OPENCLAW_MODE: "invalid" }), /exclusive/);
    assert.throws(() => resolveConfig(undefined, { SUPERALIGNED_OPENCLAW_FLUSH: "maybe" }), /flush must be/);
    assert.throws(() => resolveConfig(undefined, { SUPERALIGNED_ALLOW_DM_IN_GROUPS: "maybe" }), /boolean/);
    assert.throws(() => resolveConfig(undefined, { SUPERALIGNED_RECALL_ABSTAIN: "maybe" }), /boolean/);
    assert.throws(() => resolveConfig({ recallAbstainFloor: -1 }, {}), /greater than or equal to 0/);
    assert.throws(
      () => resolveConfig(undefined, { SUPERALIGNED_RECALL_ABSTAIN_FLOOR: "low" }),
      /greater than or equal to 0/,
    );
    assert.equal(resolveConfig(undefined, {}).recallAbstainFloor, undefined);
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
      "aclpToken",
      "aclpUrl",
      "allowDmInGroups",
      "flush",
      "graph",
      "mode",
      "recallAbstain",
      "recallAbstainFloor",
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

describe("@superaligned/openclaw dual modes, hooks, and tools", () => {
  it("registers exclusive memory capability and executes recall, capture hooks without duplicate recall, and tools", async () => {
    const token = "secret-token-1";
    const aclpToken = "aclp-hook-secret-2";
    const engine = await startMockSuperalignedServer();
    const aclp = await startMockAclpHookServer(aclpToken);

    try {
      const harness = createMockApi({
        url: engine.url,
        aclpUrl: aclp.url,
        graph: "engineering",
        token,
        aclpToken,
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

      const expectedGuidance =
        "Use superaligned_recall, superaligned_search, or superaligned_traverse for deeper context, and superaligned_apply to record durable decisions, preferences, facts, or corrections as you work.";
      const queryContext = await capability.promptBuilder({
        query: "How does Orbit deploy?",
        sessionId: "sess-cap",
        workspace: "orbit",
      });
      assert.equal(
        queryContext,
        [
          '<superaligned-memory graph="engineering">',
          "- Orbit deploys via Coolify on PostgreSQL 18.",
          "- Use strict TypeScript with zero comments.",
          "",
          expectedGuidance,
          "</superaligned-memory>",
        ].join("\n"),
      );

      assert.equal(await capability.runtime.health(), true);
      const runtimeRecall = await capability.runtime.recall("Orbit deploy", { sessionId: "sess-cap" });
      assert.equal(runtimeRecall.length, 2);

      const runtimeSearch = (await capability.runtime.search("Orbit")) as { hits: unknown[] };
      assert.equal(runtimeSearch.hits.length, 1);

      const flushPlan = capability.flushPlanResolver({ cfg: {}, nowMs: Date.UTC(2026, 11, 6, 12, 0) });
      assert.ok(flushPlan !== null);
      assert.match(flushPlan.relativePath, /^memory\/\d{4}-\d{2}-\d{2}\.md$/);

      const recallCallsBeforeHooks = engine.calls.filter((c) => c.path.endsWith("/recalls")).length;

      assert.ok(harness.hooks.before_prompt_build !== undefined);
      const recalled = await harness.hooks.before_prompt_build(
        {
          prompt: "How does Orbit deploy to production?",
          sessionId: "sess-1",
          repo: "orbit",
          agentId: "main",
          channel: "whatsapp",
          chatType: "direct",
          peer: "+15550001",
          sessionKey: "agent:main:whatsapp:direct:+15550001",
        },
        { sessionId: "sess-1" },
      );
      assert.equal(
        recalled?.prependContext,
        [
          '<superaligned-memory graph="engineering">',
          "- Orbit deploys via Coolify on PostgreSQL 18.",
          "- Use strict TypeScript with zero comments.",
          "",
          expectedGuidance,
          "</superaligned-memory>",
        ].join("\n"),
      );

      const skippedFiller = await harness.hooks.before_prompt_build(
        { prompt: "okay thanks", sessionId: "sess-1" },
        { sessionId: "sess-1" },
      );
      assert.equal(skippedFiller, undefined);

      assert.ok(harness.hooks.after_tool_call !== undefined);
      await harness.hooks.after_tool_call(
        {
          sessionId: "sess-1",
          toolName: "Write",
          toolCallId: "call-1",
          params: { file_path: "deploy.yaml" },
          result: { ok: true },
          durationMs: 42,
        },
        {
          sessionId: "sess-1",
          agentId: "main",
          channel: "whatsapp",
          chatType: "direct",
          peer: "+15550001",
          sessionKey: "agent:main:whatsapp:direct:+15550001",
          workspace: "orbit",
        },
      );

      assert.ok(harness.hooks.llm_output !== undefined);
      await harness.hooks.llm_output(
        {
          sessionId: "sess-1",
          model: "claude-sonnet-4",
          provider: "anthropic",
          usage: { input: 120, output: 30, cacheRead: 20 },
          assistantTexts: ["Orbit deploys via Coolify."],
        },
        {
          sessionId: "sess-1",
          agentId: "main",
          channel: "whatsapp",
          chatType: "direct",
          peer: "+15550001",
          workspace: "orbit",
        },
      );

      assert.ok(harness.hooks.agent_end !== undefined);
      await harness.hooks.agent_end(
        {
          sessionId: "sess-1",
          prompt: "How does Orbit deploy?",
          response: "Orbit deploys through Coolify.",
          repo: "orbit",
        },
        {
          sessionId: "sess-1",
          agentId: "main",
          channel: "whatsapp",
          chatType: "direct",
          peer: "+15550001",
          sessionKey: "agent:main:whatsapp:direct:+15550001",
        },
      );

      assert.ok(harness.hooks.before_compaction !== undefined);
      await harness.hooks.before_compaction({ sessionId: "sess-1", trigger: "auto" }, { sessionId: "sess-1" });

      assert.ok(harness.hooks.session_end !== undefined);
      await harness.hooks.session_end({ sessionId: "sess-1", reason: "completed" }, { sessionId: "sess-1" });

      const recallCallsAfterHooks = engine.calls.filter((c) => c.path.endsWith("/recalls")).length;
      assert.equal(
        recallCallsAfterHooks - recallCallsBeforeHooks,
        1,
        "only the non-filler before_prompt_build should call /recalls (no duplicate recalls from capture hooks)",
      );

      assert.deepEqual(
        aclp.captures.map((c) => c.event),
        [
          "before_prompt_build",
          "before_prompt_build",
          "after_tool_call",
          "llm_output",
          "agent_end",
          "before_compaction",
          "session_end",
        ],
      );
      assert.ok(aclp.captures.every((c) => c.captureOnly === "1"));
      assert.ok(aclp.captures.every((c) => c.authorization === `Bearer ${aclpToken}`));

      const toolCapture = aclp.captures[2];
      assert.equal(toolCapture?.body.toolName, "Write");
      assert.equal(toolCapture?.body.toolCallId, "call-1");
      assert.equal(toolCapture?.body.agentId, "main");
      assert.equal(toolCapture?.body.channel, "whatsapp");
      assert.equal(toolCapture?.body.peer, "+15550001");
      assert.equal(toolCapture?.body.workspace, "orbit");

      const llmCapture = aclp.captures[3];
      assert.deepEqual(llmCapture?.body.assistantTexts, ["Orbit deploys via Coolify."]);
      assert.equal(llmCapture?.body.agentId, "main");
      assert.equal(llmCapture?.body.model, "claude-sonnet-4");

      const agentEndCapture = aclp.captures[4];
      assert.equal(agentEndCapture?.body.response, "Orbit deploys through Coolify.");
      assert.equal(agentEndCapture?.body.channel, "whatsapp");
      assert.equal(agentEndCapture?.body.sessionKey, "agent:main:whatsapp:direct:+15550001");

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

  it("isolates group and channel recalls from DM memories unless allowDmInGroups is enabled", async () => {
    const engine = await startMockSuperalignedServer({
      nodeWorkspaces: {
        "mem-1": "openclaw:group:whatsapp:120363999@g.us",
        "mem-2": "personal-dm",
      },
    });
    const aclp = await startMockAclpHookServer();

    try {
      const isolated = createMockApi({
        url: engine.url,
        aclpUrl: aclp.url,
        graph: "default",
        mode: "exclusive",
      });
      createSuperalignedPlugin({ env: {} }).register(isolated.api);

      const groupReply = await isolated.hooks.before_prompt_build?.(
        {
          prompt: "What is the secret launch date for Orbit?",
          sessionId: "sess-g1",
          isGroup: true,
          channel: "whatsapp",
          peer: "120363999@g.us",
          repo: "personal-dm",
        },
        { sessionId: "sess-g1" },
      );
      assert.ok(groupReply?.prependContext?.includes("Orbit deploys via Coolify on PostgreSQL 18."));
      assert.ok(!groupReply?.prependContext?.includes("Use strict TypeScript with zero comments."));

      await isolated.hooks.before_prompt_build?.(
        {
          prompt: "Where does Orbit deploy in staging?",
          sessionId: "sess-g2",
          chatType: "channel",
          channel: "slack",
          peerId: "C042ENG",
        },
        { sessionId: "sess-g2" },
      );

      await isolated.hooks.before_prompt_build?.(
        {
          prompt: "Summarize the deployment runbook for Orbit.",
          sessionId: "sess-g3",
          sessionKey: "agent:main:telegram:group:-1008877",
        },
        { sessionId: "sess-g3" },
      );

      await isolated.hooks.before_prompt_build?.(
        {
          prompt: "What are my private preferences for Orbit?",
          sessionId: "sess-dm",
          chatType: "direct",
          channel: "whatsapp",
          peer: "+15551234",
          repo: "personal-dm",
        },
        { sessionId: "sess-dm" },
      );

      const recallBodies = engine.calls
        .filter((call) => call.path.endsWith("/recalls"))
        .map((call) => call.body as { workspace?: string });

      assert.deepEqual(
        recallBodies.map((b) => b.workspace),
        [
          "openclaw:group:whatsapp:120363999@g.us",
          "openclaw:group:slack:C042ENG",
          "openclaw:group:telegram:-1008877",
          "personal-dm",
        ],
      );

      assert.equal(aclp.captures[0]?.body.workspace, "openclaw:group:whatsapp:120363999@g.us");
      assert.equal(aclp.captures[2]?.body.workspace, "openclaw:group:telegram:-1008877");
      assert.equal(aclp.captures[3]?.body.workspace, "personal-dm");

      const allowed = createMockApi({
        url: engine.url,
        aclpUrl: aclp.url,
        graph: "default",
        allowDmInGroups: true,
        mode: "exclusive",
      });
      createSuperalignedPlugin({ env: {} }).register(allowed.api);

      await allowed.hooks.before_prompt_build?.(
        {
          prompt: "What is the shared Orbit roadmap?",
          sessionId: "sess-g4",
          isGroup: true,
          channel: "slack",
          peer: "C042ENG",
          repo: "orbit",
        },
        { sessionId: "sess-g4" },
      );

      const lastRecall = engine.calls.filter((call) => call.path.endsWith("/recalls")).at(-1)?.body as {
        workspace?: string;
      };
      assert.equal(lastRecall?.workspace, "orbit");
    } finally {
      await aclp.close();
      await engine.close();
    }
  });

  it("falls back to token when aclpToken is unset and supports custom injected fetch", async () => {
    const requests: Array<{ readonly url: string; readonly authorization: string | null }> = [];
    const customFetch: typeof globalThis.fetch = async (input, init) => {
      const url = typeof input === "string" ? input : input instanceof URL ? input.toString() : input.url;
      const headers = new Headers(init?.headers);
      requests.push({ url, authorization: headers.get("authorization") });
      return new Response(JSON.stringify({}), {
        status: 200,
        headers: { "content-type": "application/json" },
      });
    };

    const harness = createMockApi({
      url: "http://127.0.0.1:8787",
      aclpUrl: "http://127.0.0.1:8788/aclp",
      token: "shared-fallback-token",
    });
    createSuperalignedPlugin({ env: {}, fetch: customFetch }).register(harness.api);

    await harness.hooks.agent_end?.({
      sessionId: "sess-fetch",
      response: "Captured over injected fetch.",
    });

    assert.equal(requests.length, 1);
    assert.equal(requests[0]?.url, "http://127.0.0.1:8788/aclp/hooks/openclaw?event=agent_end&capture_only=1");
    assert.equal(requests[0]?.authorization, "Bearer shared-fallback-token");
    assert.equal(harness.warnings.length, 0);
  });

  it("registers companion mode supplements alongside memory-core", async () => {
    const engine = await startMockSuperalignedServer();
    const aclp = await startMockAclpHookServer();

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

      await deadHarness.hooks.after_tool_call?.({
        sessionId: "sess-dead",
        toolName: "Write",
        params: { file_path: "a.ts" },
      });
      await deadHarness.hooks.llm_output?.({
        sessionId: "sess-dead",
        response: "Graceful llm reply",
      });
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

  it("filters group recalls inline without GET /nodes calls and renders enriched memory metadata", async () => {
    const groupWorkspace = "openclaw:group:whatsapp:120363999@g.us";
    const enrichedEngine = await startMockSuperalignedServer({
      recallMemories: [
        {
          id: "mem-1",
          content: "Orbit deploys via Coolify on PostgreSQL 18.",
          category: "decision",
          entityRef: "repository:orbit",
          workspace: groupWorkspace,
          relations: [
            { edge: "depends_on", target: "node-pg", targetLabel: "PostgreSQL 18" },
            { edge: "supersedes", target: "mem-0" },
            { edge: "related", target: "node-extra", targetLabel: "dropped" },
          ],
        },
        {
          id: "mem-2",
          content: "Private DM secret pin 9999.",
          category: "fact",
          workspace: "personal-dm",
        },
      ],
    });
    const fallbackEngine = await startMockSuperalignedServer({
      recallMemories: [
        {
          id: "mem-inline",
          content: "Inline group note.",
          category: "fact",
          workspace: groupWorkspace,
        },
        {
          id: "mem-legacy-ok",
          content: "Legacy group note without inline workspace.",
        },
        {
          id: "mem-legacy-dm",
          content: "Legacy DM secret.",
        },
      ],
      nodeWorkspaces: {
        "mem-legacy-ok": groupWorkspace,
        "mem-legacy-dm": "personal-dm",
      },
    });
    const aclp = await startMockAclpHookServer();

    try {
      const enrichedHarness = createMockApi({
        url: enrichedEngine.url,
        aclpUrl: aclp.url,
        graph: "engineering",
        mode: "exclusive",
      });
      createSuperalignedPlugin({ env: {} }).register(enrichedHarness.api);

      const groupReply = await enrichedHarness.hooks.before_prompt_build?.(
        {
          prompt: "How does Orbit deploy to production?",
          sessionId: "sess-enriched",
          isGroup: true,
          channel: "whatsapp",
          peer: "120363999@g.us",
        },
        { sessionId: "sess-enriched" },
      );

      const expectedGuidance =
        "Use superaligned_recall, superaligned_search, or superaligned_traverse for deeper context, and superaligned_apply to record durable decisions, preferences, facts, or corrections as you work.";
      assert.equal(
        groupReply?.prependContext,
        [
          '<superaligned-memory graph="engineering">',
          "- [decision | id:mem-1 | about repository:orbit] Orbit deploys via Coolify on PostgreSQL 18.",
          "  -> depends_on PostgreSQL 18",
          "  -> supersedes mem-0",
          "",
          expectedGuidance,
          "</superaligned-memory>",
        ].join("\n"),
      );

      const enrichedNodeGets = enrichedEngine.calls.filter(
        (call) => call.method === "GET" && call.path.includes("/nodes/"),
      );
      assert.equal(enrichedNodeGets.length, 0);

      const recallReq = enrichedEngine.calls.find((call) => call.path.endsWith("/recalls"))?.body as {
        includeSource?: boolean;
        withMemories?: boolean;
        abstain?: boolean;
        workspace?: string;
      };
      assert.equal(recallReq?.includeSource, false);
      assert.equal(recallReq?.withMemories, true);
      assert.equal(recallReq?.abstain, true);
      assert.equal(recallReq?.workspace, groupWorkspace);

      const fallbackHarness = createMockApi({
        url: fallbackEngine.url,
        aclpUrl: aclp.url,
        graph: "engineering",
        mode: "exclusive",
      });
      createSuperalignedPlugin({ env: {} }).register(fallbackHarness.api);

      const fallbackReply = await fallbackHarness.hooks.before_prompt_build?.(
        {
          prompt: "Summarize group notes for Orbit.",
          sessionId: "sess-fallback",
          isGroup: true,
          channel: "whatsapp",
          peer: "120363999@g.us",
        },
        { sessionId: "sess-fallback" },
      );

      assert.ok(fallbackReply?.prependContext?.includes("- [fact | id:mem-inline] Inline group note."));
      assert.ok(fallbackReply?.prependContext?.includes("- Legacy group note without inline workspace."));
      assert.ok(!fallbackReply?.prependContext?.includes("Legacy DM secret."));

      const fallbackNodePaths = fallbackEngine.calls
        .filter((call) => call.method === "GET" && call.path.includes("/nodes/"))
        .map((call) => call.path)
        .sort();
      assert.deepEqual(fallbackNodePaths, [
        "/v1/graphs/engineering/nodes/mem-legacy-dm",
        "/v1/graphs/engineering/nodes/mem-legacy-ok",
      ]);
    } finally {
      await aclp.close();
      await fallbackEngine.close();
      await enrichedEngine.close();
    }
  });

  it("maps the abstain settings onto the recall request, from plugin config or the environment", async () => {
    const engine = await startMockSuperalignedServer();

    const recallBodies = (): (Record<string, unknown> | undefined)[] =>
      engine.calls
        .filter((call) => call.path.endsWith("/recalls"))
        .map((call) => call.body as Record<string, unknown> | undefined);

    const buildPrompt = async (
      config: SuperalignedPluginConfig,
      env: Readonly<Record<string, string | undefined>>,
    ): Promise<void> => {
      const harness = createMockApi({ url: engine.url, graph: "engineering", mode: "exclusive", ...config });
      createSuperalignedPlugin({ env }).register(harness.api);
      await harness.capabilities[0]?.promptBuilder({
        query: "How does Orbit deploy to production?",
        sessionId: "sess-abstain",
      });
    };

    try {
      await buildPrompt({ recallAbstainFloor: 12 }, {});
      await buildPrompt({}, { SUPERALIGNED_RECALL_ABSTAIN: "false", SUPERALIGNED_RECALL_ABSTAIN_FLOOR: "9.5" });
      await buildPrompt({}, {});

      const [configured, fromEnv, byDefault] = recallBodies();
      assert.equal(configured?.abstain, true);
      assert.equal(configured?.abstainFloor, 12);
      assert.equal(fromEnv?.abstain, false);
      assert.equal(fromEnv?.abstainFloor, 9.5);
      assert.equal(byDefault?.abstain, true);
      assert.ok(byDefault !== undefined && !Object.hasOwn(byDefault, "abstainFloor"));

      assert.throws(
        () => createSuperalignedPlugin({ env: {} }).register(createMockApi({ recallAbstainFloor: -4 }).api),
        /greater than or equal to 0/,
      );
    } finally {
      await engine.close();
    }
  });
});

describe("@superaligned/openclaw memory flush plan contract", () => {
  const flushResolverFor = (config?: SuperalignedPluginConfig): OpenClawMemoryFlushPlanResolver => {
    const harness = createMockApi(config);
    createSuperalignedPlugin({ env: {} }).register(harness.api);
    const capability = harness.capabilities[0];
    assert.ok(capability !== undefined);
    return capability.flushPlanResolver;
  };

  it("returns a core-shaped plan by default and opts out via memoryFlush.enabled or flush: off", () => {
    const nowMs = Date.UTC(2026, 11, 6, 9, 30);
    const plan = flushResolverFor()({ cfg: {}, nowMs });

    assert.ok(plan !== null);
    assert.match(plan.relativePath, /^memory\/\d{4}-\d{2}-\d{2}\.md$/);
    assert.equal(plan.softThresholdTokens, 4000);
    assert.equal(plan.forceFlushTranscriptBytes, 2097152);
    assert.equal(plan.reserveTokensFloor, 20000);
    assert.ok(!Object.hasOwn(plan, "model"));

    const dateStamp = plan.relativePath.replace(/^memory\//, "").replace(/\.md$/, "");
    assert.equal(plan.prompt, DEFAULT_FLUSH_PROMPT.replaceAll("YYYY-MM-DD", dateStamp));
    assert.equal(plan.systemPrompt, DEFAULT_FLUSH_SYSTEM_PROMPT.replaceAll("YYYY-MM-DD", dateStamp));

    assert.equal(
      flushResolverFor()({
        cfg: { agents: { defaults: { compaction: { memoryFlush: { enabled: false } } } } },
        nowMs,
      }),
      null,
    );
    assert.equal(flushResolverFor({ flush: "off" })({ cfg: {}, nowMs }), null);
  });

  it("honours custom thresholds, model, prompts, and the configured timezone", () => {
    const customised = flushResolverFor()({
      cfg: {
        agents: {
          defaults: {
            compaction: {
              reserveTokensFloor: 9000,
              memoryFlush: {
                softThresholdTokens: 1234,
                forceFlushTranscriptBytes: 4096,
                model: "  claude-haiku-4-5  ",
                prompt: "Flush durable notes into memory/YYYY-MM-DD.md.",
                systemPrompt: "Flush turn writing memory/YYYY-MM-DD.md.",
              },
            },
          },
        },
      },
      nowMs: Date.UTC(2026, 11, 6, 9, 30),
    });

    assert.ok(customised !== null);
    assert.equal(customised.softThresholdTokens, 1234);
    assert.equal(customised.forceFlushTranscriptBytes, 4096);
    assert.equal(customised.reserveTokensFloor, 9000);
    assert.equal(customised.model, "claude-haiku-4-5");
    assert.ok(customised.prompt.startsWith("Flush durable notes into memory/"));
    assert.ok(customised.prompt.endsWith("If no user-visible reply is needed, start with NO_REPLY."));
    assert.ok(customised.systemPrompt.endsWith("If no user-visible reply is needed, start with NO_REPLY."));

    const kiritimati = flushResolverFor()({
      cfg: { agents: { defaults: { userTimezone: "Pacific/Kiritimati" } } },
      nowMs: Date.UTC(2026, 11, 5, 23, 0),
    });

    assert.ok(kiritimati !== null);
    assert.equal(kiritimati.relativePath, "memory/2026-12-06.md");
    assert.ok(kiritimati.prompt.includes("2026-12-06"));
    assert.ok(kiritimati.systemPrompt.includes("2026-12-06"));
    assert.ok(!kiritimati.prompt.includes("YYYY-MM-DD"));
    assert.ok(!kiritimati.systemPrompt.includes("YYYY-MM-DD"));
  });
});
