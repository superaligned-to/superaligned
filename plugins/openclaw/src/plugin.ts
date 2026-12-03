import { type Client as AclpClient, createClient } from "@superaligned/aclp";
import {
  type GraphDirection,
  type GraphTraverseRequest,
  type LexicalSearchRequest,
  makeSuperalignedClient,
  type RecallRequest,
  runPromise,
  type SuperalignedClient,
} from "@superaligned/sdk";
import { applyFact, type ContextItem, recallContext } from "@superaligned/sdk/aclp";
import { resolveConfig } from "./config.ts";
import type {
  OpenClawAgentEndEvent,
  OpenClawCompactionEvent,
  OpenClawHookContext,
  OpenClawMemoryCapability,
  OpenClawMemoryCorpusSupplement,
  OpenClawMemoryFlushPlan,
  OpenClawMemoryFlushPlanInput,
  OpenClawMemoryItem,
  OpenClawMemoryPromptBuilder,
  OpenClawMemoryPromptBuilderInput,
  OpenClawMessage,
  OpenClawPluginApi,
  OpenClawPluginEntry,
  OpenClawPromptBuildEvent,
  OpenClawSessionEndEvent,
  OpenClawToolDefinition,
  ResolvedSuperalignedConfig,
  SuperalignedPluginConfig,
} from "./types.ts";

export const PLUGIN_ID = "superaligned" as const;
export const PLUGIN_NAME = "Superaligned Memory" as const;
export const PLUGIN_KIND = "memory" as const;
export const PLUGIN_VERSION = "0.1.0" as const;

export interface CreateSuperalignedPluginOptions {
  readonly config?: SuperalignedPluginConfig;
  readonly env?: Readonly<Record<string, string | undefined>>;
  readonly fetch?: typeof globalThis.fetch;
}

const isRecord = (value: unknown): value is Record<string, unknown> =>
  typeof value === "object" && value !== null && !Array.isArray(value);

const trimmed = (value: unknown): string | undefined => {
  if (typeof value !== "string") {
    return undefined;
  }
  const text = value.trim();
  return text.length > 0 ? text : undefined;
};

const optionalInt = (value: unknown): number | undefined =>
  typeof value === "number" && Number.isInteger(value) ? value : undefined;

const optionalBool = (value: unknown): boolean | undefined => (typeof value === "boolean" ? value : undefined);

const optionalStringArray = (value: unknown): string[] | undefined => {
  if (!Array.isArray(value)) {
    return undefined;
  }
  const out: string[] = [];
  for (const item of value) {
    const text = trimmed(item);
    if (text !== undefined) {
      out.push(text);
    }
  }
  return out;
};

const basename = (path: string | undefined): string | undefined => {
  if (path === undefined) {
    return undefined;
  }
  const parts = path.split("/");
  for (let idx = parts.length - 1; idx >= 0; idx -= 1) {
    const part = parts[idx];
    if (part !== undefined && part.length > 0) {
      return part;
    }
  }
  return undefined;
};

const extractMessageText = (content: unknown): string | undefined => {
  const direct = trimmed(content);
  if (direct !== undefined) {
    return direct;
  }
  if (!Array.isArray(content)) {
    return undefined;
  }
  const parts: string[] = [];
  for (const block of content) {
    if (isRecord(block) && block.type === "text") {
      const text = trimmed(block.text);
      if (text !== undefined) {
        parts.push(text);
      }
    }
  }
  return parts.length > 0 ? parts.join("\n") : undefined;
};

const lastMessageText = (messages: readonly OpenClawMessage[] | undefined, role: string): string | undefined => {
  if (messages === undefined) {
    return undefined;
  }
  for (let idx = messages.length - 1; idx >= 0; idx -= 1) {
    const msg = messages[idx];
    if (msg !== undefined && msg.role === role) {
      const text = extractMessageText(msg.content);
      if (text !== undefined) {
        return text;
      }
    }
  }
  return undefined;
};

const sessionIdOf = (eventSessionId: string | undefined, ctx: OpenClawHookContext | undefined): string | undefined =>
  trimmed(eventSessionId) ?? trimmed(ctx?.sessionId) ?? trimmed(ctx?.sessionKey);

const workspaceOf = (
  event: { readonly workspace?: string; readonly repo?: string; readonly cwd?: string },
  ctx: OpenClawHookContext | undefined,
): string | undefined =>
  trimmed(event.workspace) ??
  trimmed(event.repo) ??
  trimmed(ctx?.workspace) ??
  basename(trimmed(event.cwd ?? ctx?.cwd));

const errorText = (error: unknown): string => (error instanceof Error ? error.message : String(error));

const warn = (api: OpenClawPluginApi, context: string, error: unknown): void => {
  api.logger?.warn?.(`[superaligned] ${context}: ${errorText(error)}`);
};

const formatMemoryBlock = (graph: string, items: readonly ContextItem[]): string | undefined => {
  if (items.length === 0) {
    return undefined;
  }
  const lines = items.map((item) => `- ${item.content}`);
  return `<superaligned-memory graph="${graph}">\n${lines.join("\n")}\n</superaligned-memory>`;
};

const systemGuidanceFor = (cfg: ResolvedSuperalignedConfig): string =>
  [
    `Superaligned persistent knowledge graph memory is active on graph "${cfg.graph}" (${cfg.mode} mode).`,
    "Use superaligned_recall before answering questions about prior decisions, user preferences, or project history.",
    "Use superaligned_search for exact entity names or identifiers and superaligned_traverse to inspect connected nodes.",
    "Use superaligned_apply to record durable decisions, facts, preferences, or corrections without duplicating existing facts.",
  ].join(" ");

const parseDirection = (value: unknown): GraphDirection | undefined => {
  if (value === "outgoing" || value === "incoming" || value === "both") {
    return value;
  }
  return undefined;
};

export const createSuperalignedPlugin = (options?: CreateSuperalignedPluginOptions): OpenClawPluginEntry => ({
  id: PLUGIN_ID,
  name: PLUGIN_NAME,
  kind: PLUGIN_KIND,
  register(api: OpenClawPluginApi): void {
    const cfg = resolveConfig(api.pluginConfig ?? api.config ?? options?.config, options?.env);

    let clientPromise: Promise<SuperalignedClient> | undefined;
    const getClient = (): Promise<SuperalignedClient> => {
      if (clientPromise === undefined) {
        clientPromise = runPromise(
          makeSuperalignedClient({
            baseUrl: cfg.url,
            timeoutMs: cfg.timeoutMs,
            ...(cfg.token === undefined ? {} : { bearer: cfg.token }),
            ...(options?.fetch === undefined ? {} : { fetch: options.fetch }),
          }),
        );
      }
      return clientPromise;
    };

    const aclpClient: AclpClient = createClient({
      url: cfg.aclpUrl,
      timeoutMs: cfg.timeoutMs,
      client: {
        name: "openclaw-superaligned",
        version: PLUGIN_VERSION,
        harness: { name: "openclaw" },
      },
      ...(cfg.token === undefined ? {} : { authorization: `Bearer ${cfg.token}` }),
      onError: (error) => warn(api, "aclp notification error", error),
    });

    const flushAclpSafe = async (): Promise<void> => {
      try {
        await aclpClient.flush();
      } catch (error) {
        warn(api, "aclp flush failed", error);
      }
    };

    const safeRecall = async (
      prompt: string,
      sessionId: string,
      opts?: {
        readonly graph?: string;
        readonly limit?: number;
        readonly workspace?: string;
        readonly skipFiller?: boolean;
      },
    ): Promise<readonly OpenClawMemoryItem[]> => {
      try {
        const client = await getClient();
        const reply = await recallContext(
          client,
          {
            sessionId,
            content: [{ type: "text", text: prompt }],
            ...(opts?.workspace === undefined ? {} : { structuredContent: { repo: opts.workspace } }),
          },
          {
            graph: opts?.graph ?? cfg.graph,
            limit: opts?.limit ?? cfg.recallLimit,
            ...(opts?.skipFiller === undefined ? {} : { skipFiller: opts.skipFiller }),
          },
        );
        return reply.context;
      } catch (error) {
        warn(api, "recall failed", error);
        return [];
      }
    };

    const emitCompactionFlush = async (sessionId: string, reason?: string): Promise<void> => {
      try {
        aclpClient.notify("context.compaction.requested", {
          sessionId,
          ...(reason === undefined ? {} : { reason }),
        });
      } catch (error) {
        warn(api, "aclp compaction notify failed", error);
        return;
      }
      await flushAclpSafe();
    };

    const emitSessionEnded = async (sessionId: string, reason?: string): Promise<void> => {
      try {
        aclpClient.notify("session.ended", {
          sessionId,
          ...(reason === undefined ? {} : { reason }),
        });
      } catch (error) {
        warn(api, "aclp session_end notify failed", error);
        return;
      }
      await flushAclpSafe();
    };

    const promptBuilder: OpenClawMemoryPromptBuilder = async (input?: OpenClawMemoryPromptBuilderInput) => {
      const query = trimmed(input?.query ?? input?.prompt);
      if (query === undefined) {
        return systemGuidanceFor(cfg);
      }
      const items = await safeRecall(query, trimmed(input?.sessionId) ?? "openclaw-prompt", {
        ...(input?.workspace === undefined ? {} : { workspace: input.workspace }),
      });
      return formatMemoryBlock(cfg.graph, items);
    };

    if (cfg.mode === "exclusive") {
      const capability: OpenClawMemoryCapability = {
        id: PLUGIN_ID,
        promptBuilder,
        flushPlanResolver: (input: OpenClawMemoryFlushPlanInput): OpenClawMemoryFlushPlan => {
          const sessionId = trimmed(input.sessionId);
          const reason = trimmed(input.reason) ?? "compaction";
          return {
            shouldFlush: sessionId !== undefined,
            reason,
            ...(sessionId === undefined ? {} : { sessionId }),
            execute: async () => {
              if (sessionId !== undefined) {
                await emitCompactionFlush(sessionId, reason);
              }
            },
          };
        },
        runtime: {
          recall: async (query, recallOpts) =>
            safeRecall(query, trimmed(recallOpts?.sessionId) ?? "openclaw-runtime", {
              skipFiller: false,
              ...(recallOpts?.graph === undefined ? {} : { graph: recallOpts.graph }),
              ...(recallOpts?.limit === undefined ? {} : { limit: recallOpts.limit }),
              ...(recallOpts?.workspace === undefined ? {} : { workspace: recallOpts.workspace }),
            }),
          search: async (text, searchOpts) => {
            try {
              const client = await getClient();
              const request: LexicalSearchRequest = {
                text,
                ...(searchOpts?.limit === undefined ? {} : { limit: searchOpts.limit }),
              };
              return await runPromise(client.graphs.search.lexical(searchOpts?.graph ?? cfg.graph, request));
            } catch (error) {
              warn(api, "search failed", error);
              return { graph: searchOpts?.graph ?? cfg.graph, revision: 0, hits: [] };
            }
          },
          flush: async (sessionId, reason) => emitCompactionFlush(sessionId, reason ?? "manual"),
          health: async () => {
            try {
              const client = await getClient();
              const status = await runPromise(client.health());
              return status.ok;
            } catch {
              return false;
            }
          },
        },
        publicArtifacts: {
          provider: PLUGIN_ID,
          graph: cfg.graph,
          url: cfg.url,
          aclpUrl: cfg.aclpUrl,
          mode: cfg.mode,
          listArtifacts: async () => [
            {
              name: cfg.graph,
              kind: "knowledge-graph",
              uri: `${cfg.url}/v1/graphs/${encodeURIComponent(cfg.graph)}`,
            },
          ],
        },
      };
      api.registerMemoryCapability?.(capability);
    } else {
      api.registerMemoryPromptSupplement?.(promptBuilder);
      const corpusSupplement: OpenClawMemoryCorpusSupplement = {
        id: PLUGIN_ID,
        search: async (query, searchOpts) => {
          const items = await safeRecall(query, trimmed(searchOpts?.sessionId) ?? "openclaw-corpus", {
            skipFiller: false,
            ...(searchOpts?.limit === undefined ? {} : { limit: searchOpts.limit }),
            ...(searchOpts?.workspace === undefined ? {} : { workspace: searchOpts.workspace }),
          });
          return items.map((item) => ({
            ...(item.id === undefined ? {} : { id: item.id }),
            content: item.content,
            source: `superaligned:${cfg.graph}`,
          }));
        },
        write: async (content, writeOpts) => {
          const client = await getClient();
          return applyFact(client, {
            graph: cfg.graph,
            content,
            ...(writeOpts?.category === undefined ? {} : { category: writeOpts.category }),
            ...(writeOpts?.sessionId === undefined ? {} : { sessionKey: writeOpts.sessionId }),
            ...(writeOpts?.workspace === undefined ? {} : { workspace: writeOpts.workspace }),
            ...(writeOpts?.entityRef === undefined ? {} : { entityRef: writeOpts.entityRef }),
          });
        },
      };
      api.registerMemoryCorpusSupplement?.(corpusSupplement);
    }

    api.on("before_prompt_build", async (event: OpenClawPromptBuildEvent, ctx?: OpenClawHookContext) => {
      const prompt = trimmed(event.prompt);
      if (prompt === undefined) {
        return undefined;
      }
      const sessionId = sessionIdOf(event.sessionId, ctx) ?? "openclaw-session";
      const workspace = workspaceOf(event, ctx);
      const items = await safeRecall(prompt, sessionId, {
        ...(workspace === undefined ? {} : { workspace }),
      });
      const prependContext = formatMemoryBlock(cfg.graph, items);
      return prependContext === undefined ? undefined : { prependContext };
    });

    api.on("agent_end", async (event: OpenClawAgentEndEvent, ctx?: OpenClawHookContext) => {
      const sessionId = sessionIdOf(event.sessionId, ctx);
      if (sessionId === undefined) {
        return;
      }
      const workspace = workspaceOf(event, ctx);
      const userText = trimmed(event.prompt) ?? trimmed(event.userMessage) ?? lastMessageText(event.messages, "user");
      const assistantText =
        trimmed(event.response) ?? trimmed(event.assistantMessage) ?? lastMessageText(event.messages, "assistant");

      let queued = false;
      try {
        if (userText !== undefined) {
          aclpClient.notify("input.submitted", {
            sessionId,
            content: [{ type: "text", text: userText }],
            ...(workspace === undefined ? {} : { structuredContent: { repo: workspace } }),
          });
          queued = true;
        }
        if (assistantText !== undefined) {
          aclpClient.notify("model.finished", {
            sessionId,
            outcome: {
              status: "succeeded",
              output: { content: [{ type: "text", text: assistantText }] },
            },
          });
          queued = true;
        }
      } catch (error) {
        warn(api, "aclp agent_end notify failed", error);
        return;
      }
      if (queued) {
        await flushAclpSafe();
      }
    });

    api.on("before_compaction", async (event: OpenClawCompactionEvent, ctx?: OpenClawHookContext) => {
      const sessionId = sessionIdOf(event.sessionId, ctx);
      if (sessionId === undefined) {
        return;
      }
      const reason = trimmed(event.reason) ?? trimmed(event.trigger);
      await emitCompactionFlush(sessionId, reason);
    });

    api.on("session_end", async (event: OpenClawSessionEndEvent, ctx?: OpenClawHookContext) => {
      const sessionId = sessionIdOf(event.sessionId, ctx);
      if (sessionId === undefined) {
        return;
      }
      await emitSessionEnded(sessionId, trimmed(event.reason));
    });

    const tools: readonly OpenClawToolDefinition[] = [
      {
        name: "superaligned_recall",
        description: "Recall token-budgeted memories from the Superaligned knowledge graph for a prompt.",
        promptGuidance:
          "Call before answering questions about past decisions, preferences, project conventions, or historical context.",
        inputSchema: {
          type: "object",
          additionalProperties: false,
          required: ["prompt"],
          properties: {
            prompt: { type: "string", minLength: 1 },
            graph: { type: "string", minLength: 1 },
            limit: { type: "integer", minimum: 1, maximum: 50 },
            workspace: { type: "string" },
            sessionKey: { type: "string" },
            abstain: { type: "boolean" },
          },
        },
        execute: async (args, ctx) => {
          const prompt = trimmed(args.prompt);
          if (prompt === undefined) {
            throw new Error("superaligned_recall requires a non-empty prompt");
          }
          const graph = trimmed(args.graph) ?? cfg.graph;
          const limit = optionalInt(args.limit) ?? cfg.recallLimit;
          const sessionKey = trimmed(args.sessionKey) ?? sessionIdOf(undefined, ctx);
          const workspace = trimmed(args.workspace) ?? trimmed(ctx?.workspace);
          const abstain = optionalBool(args.abstain);
          const request: RecallRequest = {
            prompt,
            limit,
            withMemories: true,
            ...(sessionKey === undefined ? {} : { sessionKey }),
            ...(workspace === undefined ? {} : { workspace }),
            ...(abstain === undefined ? {} : { abstain }),
          };
          const client = await getClient();
          return runPromise(client.graphs.recall(graph, request));
        },
      },
      {
        name: "superaligned_search",
        description: "Run BM25 lexical search over nodes in a Superaligned graph.",
        promptGuidance:
          "Use when looking up exact entity names, identifiers, error strings, or specific keywords in the graph.",
        inputSchema: {
          type: "object",
          additionalProperties: false,
          required: ["text"],
          properties: {
            text: { type: "string", minLength: 1 },
            graph: { type: "string", minLength: 1 },
            limit: { type: "integer", minimum: 1, maximum: 1000 },
            asOf: { type: "string" },
            revision: { type: "integer", minimum: 0 },
          },
        },
        execute: async (args) => {
          const text = trimmed(args.text);
          if (text === undefined) {
            throw new Error("superaligned_search requires a non-empty text query");
          }
          const graph = trimmed(args.graph) ?? cfg.graph;
          const limit = optionalInt(args.limit);
          const asOf = trimmed(args.asOf);
          const revision = optionalInt(args.revision);
          const request: LexicalSearchRequest = {
            text,
            ...(limit === undefined ? {} : { limit }),
            ...(asOf === undefined ? {} : { as_of: asOf }),
            ...(revision === undefined ? {} : { revision }),
          };
          const client = await getClient();
          return runPromise(client.graphs.search.lexical(graph, request));
        },
      },
      {
        name: "superaligned_traverse",
        description: "Walk edges from one or more seed node IDs in a Superaligned graph.",
        promptGuidance:
          "Use after recall or lexical search to inspect connected entities, decisions, and supporting or contradicting edges.",
        inputSchema: {
          type: "object",
          additionalProperties: false,
          required: ["seeds"],
          properties: {
            seeds: {
              type: "array",
              minItems: 1,
              items: { type: "string", minLength: 1 },
            },
            graph: { type: "string", minLength: 1 },
            edgeTypes: { type: "array", items: { type: "string", minLength: 1 } },
            direction: { type: "string", enum: ["outgoing", "incoming", "both"] },
            maxHops: { type: "integer", minimum: 0 },
            maxNodes: { type: "integer", minimum: 1 },
          },
        },
        execute: async (args) => {
          const seeds = optionalStringArray(args.seeds);
          if (seeds === undefined || seeds.length === 0) {
            throw new Error("superaligned_traverse requires at least one seed node ID");
          }
          const graph = trimmed(args.graph) ?? cfg.graph;
          const edgeTypes = optionalStringArray(args.edgeTypes);
          const direction = parseDirection(args.direction);
          const maxHops = optionalInt(args.maxHops);
          const maxNodes = optionalInt(args.maxNodes);
          const request: GraphTraverseRequest = {
            seeds,
            ...(edgeTypes === undefined ? {} : { edge_types: edgeTypes }),
            ...(direction === undefined ? {} : { direction }),
            ...(maxHops === undefined ? {} : { max_hops: maxHops }),
            ...(maxNodes === undefined ? {} : { max_nodes: maxNodes }),
          };
          const client = await getClient();
          return runPromise(client.graphs.traverse(graph, request));
        },
      },
      {
        name: "superaligned_apply",
        description: "Apply an atomic batch of graph operations or write a durable memory fact to Superaligned.",
        promptGuidance:
          "Use to persist durable decisions, facts, preferences, commitments, or corrections. Search first and supersede or update instead of duplicating.",
        inputSchema: {
          type: "object",
          additionalProperties: false,
          properties: {
            graph: { type: "string", minLength: 1 },
            operations: {
              type: "array",
              minItems: 1,
              items: { type: "object" },
            },
            content: { type: "string", minLength: 1 },
            category: { type: "string", minLength: 1 },
            sessionKey: { type: "string" },
            workspace: { type: "string" },
            entityRef: { type: "string" },
            idempotencyKey: { type: "string" },
          },
        },
        execute: async (args, ctx) => {
          const graph = trimmed(args.graph) ?? cfg.graph;
          const sessionKey = trimmed(args.sessionKey) ?? sessionIdOf(undefined, ctx);
          const idempotencyKey = trimmed(args.idempotencyKey);
          const client = await getClient();

          if (Array.isArray(args.operations)) {
            const operations: Record<string, unknown>[] = [];
            for (const entry of args.operations) {
              if (!isRecord(entry)) {
                throw new Error("superaligned_apply operations entries must be objects");
              }
              operations.push(entry);
            }
            if (operations.length === 0) {
              throw new Error("superaligned_apply operations must be non-empty");
            }
            return runPromise(
              client.graphs.apply(graph, {
                operations,
                ...(sessionKey === undefined ? {} : { session_key: sessionKey }),
                ...(idempotencyKey === undefined ? {} : { idempotency_key: idempotencyKey }),
              }),
            );
          }

          const content = trimmed(args.content);
          if (content === undefined) {
            throw new Error("superaligned_apply requires either operations or content");
          }
          const category = trimmed(args.category);
          const workspace = trimmed(args.workspace) ?? trimmed(ctx?.workspace);
          const entityRef = trimmed(args.entityRef);
          return applyFact(client, {
            graph,
            content,
            ...(category === undefined ? {} : { category }),
            ...(sessionKey === undefined ? {} : { sessionKey }),
            ...(workspace === undefined ? {} : { workspace }),
            ...(entityRef === undefined ? {} : { entityRef }),
            ...(idempotencyKey === undefined ? {} : { idempotencyKey }),
          });
        },
      },
    ];

    for (const tool of tools) {
      api.registerTool?.(tool);
    }
  },
});
