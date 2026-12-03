import {
  type GraphDirection,
  type GraphTraverseRequest,
  type LexicalSearchRequest,
  makeSuperalignedClient,
  type RecalledMemory,
  type RecallRequest,
  runPromise,
  type SuperalignedClient,
} from "@superaligned/sdk";
import {
  applyFact,
  buildContextItems,
  type ContextItem,
  DEFAULT_MAX_BYTES,
  isFillerPrompt,
} from "@superaligned/sdk/aclp";
import { resolveConfig } from "./config.ts";
import type {
  OpenClawAfterToolCallEvent,
  OpenClawAgentEndEvent,
  OpenClawCompactionEvent,
  OpenClawHookContext,
  OpenClawLlmOutputEvent,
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
  OpenClawScopeFields,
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

interface ResolvedOpenClawScope {
  readonly sessionKey?: string;
  readonly agentId?: string;
  readonly channel?: string;
  readonly chatType?: string;
  readonly isGroup?: boolean;
  readonly isGroupChat: boolean;
  readonly peer?: string;
  readonly cwd?: string;
  readonly workspace?: string;
  readonly captureFields: Record<string, unknown>;
}

const GROUP_SESSION_RE = /(?:^|:)([^:]+):(?:group|channel):(.+)$/i;
const GROUP_MARKER_RE = /:(?:group|channel):/i;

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
  const parts = path.split(/[/\\]/);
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

const sessionIdOf = (
  eventSessionId: string | undefined,
  ctx: OpenClawHookContext | undefined,
  eventSessionKey?: string,
): string | undefined =>
  trimmed(eventSessionId) ?? trimmed(ctx?.sessionId) ?? trimmed(eventSessionKey) ?? trimmed(ctx?.sessionKey);

const peerOf = (source: OpenClawScopeFields | undefined): string | undefined => {
  if (source === undefined) {
    return undefined;
  }
  if (typeof source.peer === "string") {
    const direct = trimmed(source.peer);
    if (direct !== undefined) {
      return direct;
    }
  } else if (isRecord(source.peer)) {
    const nested = trimmed(source.peer.id);
    if (nested !== undefined) {
      return nested;
    }
  }
  return trimmed(source.peerId) ?? trimmed(source.groupId) ?? trimmed(source.conversationId);
};

const resolveScope = (
  event: OpenClawScopeFields,
  ctx: OpenClawHookContext | undefined,
  fallbackSessionId: string,
  allowDmInGroups: boolean,
): ResolvedOpenClawScope => {
  const sessionKey = trimmed(event.sessionKey) ?? trimmed(ctx?.sessionKey);
  const agentId = trimmed(event.agentId) ?? trimmed(ctx?.agentId);
  const explicitChannel =
    trimmed(event.channel) ??
    trimmed(ctx?.channel) ??
    trimmed(event.channelId) ??
    trimmed(ctx?.channelId) ??
    trimmed(event.messageProvider) ??
    trimmed(ctx?.messageProvider);
  const chatType = trimmed(event.chatType) ?? trimmed(ctx?.chatType);
  const explicitPeer = peerOf(event) ?? peerOf(ctx);

  const sessionMatch = sessionKey === undefined ? null : GROUP_SESSION_RE.exec(sessionKey);
  const hasGroupMarker = sessionKey !== undefined && GROUP_MARKER_RE.test(sessionKey);
  const channel = explicitChannel ?? trimmed(sessionMatch?.[1]);
  const peer = explicitPeer ?? trimmed(sessionMatch?.[2]);

  const normalizedChatType = chatType?.toLowerCase();
  const explicitIsGroup =
    typeof event.isGroup === "boolean" ? event.isGroup : typeof ctx?.isGroup === "boolean" ? ctx.isGroup : undefined;
  const inferredGroup =
    normalizedChatType === "group" ||
    normalizedChatType === "channel" ||
    trimmed(event.groupId) !== undefined ||
    trimmed(ctx?.groupId) !== undefined ||
    hasGroupMarker;
  const isGroup = explicitIsGroup ?? (inferredGroup ? true : undefined);
  const isGroupChat = explicitIsGroup === true || (explicitIsGroup !== false && inferredGroup);

  const cwd = trimmed(event.cwd) ?? trimmed(event.workspaceDir) ?? trimmed(ctx?.cwd) ?? trimmed(ctx?.workspaceDir);
  const baseWorkspace =
    trimmed(event.workspace) ?? trimmed(event.repo) ?? trimmed(ctx?.workspace) ?? trimmed(ctx?.repo) ?? basename(cwd);
  const workspace =
    isGroupChat && !allowDmInGroups
      ? `openclaw:group:${channel ?? "unknown"}:${peer ?? sessionKey ?? fallbackSessionId}`
      : baseWorkspace;

  const captureFields: Record<string, unknown> = {
    ...(sessionKey === undefined ? {} : { sessionKey }),
    ...(agentId === undefined ? {} : { agentId }),
    ...(channel === undefined ? {} : { channel }),
    ...(chatType === undefined ? {} : { chatType }),
    ...(isGroup === undefined ? {} : { isGroup }),
    ...(peer === undefined ? {} : { peer }),
    ...(cwd === undefined ? {} : { cwd }),
    ...(workspace === undefined ? {} : { workspace, repo: workspace }),
  };

  return {
    ...(sessionKey === undefined ? {} : { sessionKey }),
    ...(agentId === undefined ? {} : { agentId }),
    ...(channel === undefined ? {} : { channel }),
    ...(chatType === undefined ? {} : { chatType }),
    ...(isGroup === undefined ? {} : { isGroup }),
    isGroupChat,
    ...(peer === undefined ? {} : { peer }),
    ...(cwd === undefined ? {} : { cwd }),
    ...(workspace === undefined ? {} : { workspace }),
    captureFields,
  };
};

const errorText = (error: unknown): string => (error instanceof Error ? error.message : String(error));

const warn = (api: OpenClawPluginApi, context: string, error: unknown): void => {
  api.logger?.warn?.(`[superaligned] ${context}: ${errorText(error)}`);
};

const LIVE_LOOP_GUIDANCE =
  "Use superaligned_recall, superaligned_search, or superaligned_traverse for deeper context, and superaligned_apply to record durable decisions, preferences, facts, or corrections as you work.";

const formatRecalledMemory = (mem: RecalledMemory): string => {
  const category = trimmed(mem.category);
  const entityRef = trimmed(mem.entityRef);
  const relLines: string[] = [];
  if (mem.relations !== undefined) {
    for (const rel of mem.relations) {
      if (relLines.length >= 2) {
        break;
      }
      const edge = trimmed(rel.edge);
      const target = trimmed(rel.targetLabel) ?? trimmed(rel.target);
      if (edge !== undefined && target !== undefined) {
        relLines.push(`  -> ${edge} ${target}`);
      }
    }
  }
  if (category === undefined && entityRef === undefined && relLines.length === 0) {
    return mem.content;
  }
  let out: string;
  if (category !== undefined || entityRef !== undefined) {
    const meta: string[] = [];
    if (category !== undefined) {
      meta.push(category);
    }
    const id = trimmed(mem.id);
    if (id !== undefined) {
      meta.push(`id:${id}`);
    }
    if (entityRef !== undefined) {
      meta.push(`about ${entityRef}`);
    }
    out = `[${meta.join(" | ")}] ${mem.content}`;
  } else {
    out = mem.content;
  }
  if (relLines.length > 0) {
    out = `${out}\n${relLines.join("\n")}`;
  }
  return out;
};

const formatMemoryBlock = (graph: string, items: readonly ContextItem[]): string | undefined => {
  const lines: string[] = [];
  for (const item of items) {
    const text = item.content.trim();
    if (text.length === 0) {
      continue;
    }
    lines.push(text.startsWith("- ") || text.startsWith("* ") ? text : `- ${text}`);
  }
  if (lines.length === 0) {
    return undefined;
  }
  return `<superaligned-memory graph="${graph}">\n${lines.join("\n")}\n\n${LIVE_LOOP_GUIDANCE}\n</superaligned-memory>`;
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
    const fetchImpl = options?.fetch ?? globalThis.fetch;
    const hookToken = cfg.aclpToken ?? cfg.token;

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

    const aclpHookUrl = (event: string): string => {
      const normalized = cfg.aclpUrl.replace(/\/+$/, "");
      const hookPath = normalized.endsWith("/hooks/openclaw")
        ? normalized
        : normalized.endsWith("/aclp")
          ? `${normalized}/hooks/openclaw`
          : `${normalized}/aclp/hooks/openclaw`;
      return `${hookPath}?event=${encodeURIComponent(event)}&capture_only=1`;
    };

    const postCaptureHook = async (event: string, payload: Record<string, unknown>): Promise<void> => {
      try {
        const headers: Record<string, string> = { "content-type": "application/json" };
        if (hookToken !== undefined) {
          headers.authorization = `Bearer ${hookToken}`;
        }
        const response = await fetchImpl(aclpHookUrl(event), {
          method: "POST",
          headers,
          body: JSON.stringify(payload),
          signal: AbortSignal.timeout(cfg.timeoutMs),
        });
        if (!response.ok) {
          const detail = (await response.text().catch(() => "")).trim();
          warn(api, `aclp hook ${event} returned HTTP ${response.status}`, detail || response.statusText);
        }
      } catch (error) {
        warn(api, `aclp hook ${event} failed`, error);
      }
    };

    const safeRecall = async (
      prompt: string,
      sessionId: string,
      opts?: {
        readonly graph?: string;
        readonly limit?: number;
        readonly workspace?: string;
        readonly requireWorkspace?: string;
        readonly skipFiller?: boolean;
      },
    ): Promise<readonly OpenClawMemoryItem[]> => {
      try {
        const skipFiller = opts?.skipFiller ?? true;
        if (prompt.trim().length === 0 || (skipFiller && isFillerPrompt(prompt))) {
          return [];
        }
        const client = await getClient();
        const targetGraph = opts?.graph ?? cfg.graph;
        const limit = opts?.limit ?? cfg.recallLimit;
        const workspace = trimmed(opts?.workspace);
        const request: RecallRequest = {
          prompt,
          sessionKey: sessionId,
          limit,
          withMemories: true,
          includeSource: false,
          abstain: true,
          ...(workspace === undefined ? {} : { workspace }),
        };
        const result = await runPromise(client.graphs.recall(targetGraph, request));
        const required = opts?.requireWorkspace;
        if (result.memories === undefined) {
          if (required !== undefined || result.context.trim().length === 0) {
            return [];
          }
          return buildContextItems([{ content: result.context }], {
            maxItems: limit,
            maxBytes: DEFAULT_MAX_BYTES,
          });
        }
        let memories: readonly RecalledMemory[] = result.memories;
        if (required !== undefined && memories.length > 0) {
          const checked = await Promise.all(
            memories.map(async (mem): Promise<RecalledMemory | undefined> => {
              if (mem.workspace !== undefined) {
                return mem.workspace.trim() === required ? mem : undefined;
              }
              if (mem.id.trim().length === 0) {
                return undefined;
              }
              try {
                const node = await runPromise(client.graphs.nodes.get(targetGraph, mem.id));
                const ws =
                  typeof node.properties?.workspace === "string" ? node.properties.workspace.trim() : undefined;
                return ws === required ? mem : undefined;
              } catch {
                return undefined;
              }
            }),
          );
          memories = checked.filter((mem): mem is RecalledMemory => mem !== undefined);
        }
        const rawItems: ContextItem[] = memories.map((mem) => {
          const content = formatRecalledMemory(mem);
          return mem.id.length > 0 ? { id: mem.id, content } : { content };
        });
        return buildContextItems(rawItems, {
          maxItems: limit,
          maxBytes: DEFAULT_MAX_BYTES,
        });
      } catch (error) {
        warn(api, "recall failed", error);
        return [];
      }
    };

    const emitCompactionFlush = async (
      sessionId: string,
      reason?: string,
      scopeFields?: Record<string, unknown>,
    ): Promise<void> => {
      await postCaptureHook("before_compaction", {
        sessionId,
        ...(reason === undefined ? {} : { reason }),
        ...(scopeFields ?? {}),
      });
    };

    const emitSessionEnded = async (
      sessionId: string,
      reason?: string,
      scopeFields?: Record<string, unknown>,
    ): Promise<void> => {
      await postCaptureHook("session_end", {
        sessionId,
        ...(reason === undefined ? {} : { reason }),
        ...(scopeFields ?? {}),
      });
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
      const sessionId = sessionIdOf(event.sessionId, ctx, event.sessionKey) ?? "openclaw-session";
      const scope = resolveScope(event, ctx, sessionId, cfg.allowDmInGroups);
      const [items] = await Promise.all([
        safeRecall(prompt, sessionId, {
          ...(scope.workspace === undefined ? {} : { workspace: scope.workspace }),
          ...(scope.isGroupChat && !cfg.allowDmInGroups && scope.workspace !== undefined
            ? { requireWorkspace: scope.workspace }
            : {}),
        }),
        postCaptureHook("before_prompt_build", {
          sessionId,
          prompt,
          ...scope.captureFields,
        }),
      ]);
      const prependContext = formatMemoryBlock(cfg.graph, items);
      return prependContext === undefined ? undefined : { prependContext };
    });

    api.on("after_tool_call", async (event: OpenClawAfterToolCallEvent, ctx?: OpenClawHookContext) => {
      const sessionId = sessionIdOf(event.sessionId, ctx, event.sessionKey);
      const toolName = trimmed(event.toolName);
      if (sessionId === undefined || toolName === undefined) {
        return;
      }
      const scope = resolveScope(event, ctx, sessionId, cfg.allowDmInGroups);
      const toolCallId = trimmed(event.toolCallId);
      const error = trimmed(event.error);
      await postCaptureHook("after_tool_call", {
        sessionId,
        toolName,
        ...(toolCallId === undefined ? {} : { toolCallId }),
        ...(event.params === undefined ? {} : { params: event.params }),
        ...(event.result === undefined ? {} : { result: event.result }),
        ...(error === undefined ? {} : { error }),
        ...(typeof event.durationMs === "number" ? { durationMs: event.durationMs } : {}),
        ...scope.captureFields,
      });
    });

    api.on("llm_output", async (event: OpenClawLlmOutputEvent, ctx?: OpenClawHookContext) => {
      const sessionId = sessionIdOf(event.sessionId, ctx, event.sessionKey);
      if (sessionId === undefined) {
        return;
      }
      const scope = resolveScope(event, ctx, sessionId, cfg.allowDmInGroups);
      const response = trimmed(event.response);
      const assistantMessage = trimmed(event.assistantMessage);
      const assistantMessageSnake = trimmed(event.assistant_message);
      const text = trimmed(event.text);
      const assistantTexts = optionalStringArray(event.assistantTexts);
      const provider = trimmed(event.provider);
      await postCaptureHook("llm_output", {
        sessionId,
        ...(response === undefined ? {} : { response }),
        ...(assistantMessage === undefined ? {} : { assistantMessage }),
        ...(assistantMessageSnake === undefined ? {} : { assistant_message: assistantMessageSnake }),
        ...(text === undefined ? {} : { text }),
        ...(assistantTexts === undefined || assistantTexts.length === 0 ? {} : { assistantTexts }),
        ...(event.output === undefined ? {} : { output: event.output }),
        ...(event.messages === undefined ? {} : { messages: event.messages }),
        ...(event.model === undefined ? {} : { model: event.model }),
        ...(provider === undefined ? {} : { provider }),
        ...(event.usage === undefined ? {} : { usage: event.usage }),
        ...scope.captureFields,
      });
    });

    api.on("agent_end", async (event: OpenClawAgentEndEvent, ctx?: OpenClawHookContext) => {
      const sessionId = sessionIdOf(event.sessionId, ctx, event.sessionKey);
      if (sessionId === undefined) {
        return;
      }
      const scope = resolveScope(event, ctx, sessionId, cfg.allowDmInGroups);
      const userText = trimmed(event.prompt) ?? trimmed(event.userMessage) ?? lastMessageText(event.messages, "user");
      const assistantText =
        trimmed(event.response) ?? trimmed(event.assistantMessage) ?? lastMessageText(event.messages, "assistant");
      const status = trimmed(event.status);
      await postCaptureHook("agent_end", {
        sessionId,
        ...(userText === undefined ? {} : { prompt: userText }),
        ...(assistantText === undefined ? {} : { response: assistantText }),
        ...(event.messages === undefined ? {} : { messages: event.messages }),
        ...(status === undefined ? {} : { status }),
        ...scope.captureFields,
      });
    });

    api.on("before_compaction", async (event: OpenClawCompactionEvent, ctx?: OpenClawHookContext) => {
      const sessionId = sessionIdOf(event.sessionId, ctx, event.sessionKey);
      if (sessionId === undefined) {
        return;
      }
      const scope = resolveScope(event, ctx, sessionId, cfg.allowDmInGroups);
      const reason = trimmed(event.reason) ?? trimmed(event.trigger);
      await emitCompactionFlush(sessionId, reason, scope.captureFields);
    });

    api.on("session_end", async (event: OpenClawSessionEndEvent, ctx?: OpenClawHookContext) => {
      const sessionId = sessionIdOf(event.sessionId, ctx, event.sessionKey);
      if (sessionId === undefined) {
        return;
      }
      const scope = resolveScope(event, ctx, sessionId, cfg.allowDmInGroups);
      await emitSessionEnded(sessionId, trimmed(event.reason), scope.captureFields);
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
          const scope = resolveScope({}, ctx, sessionKey ?? "openclaw-tool", cfg.allowDmInGroups);
          const workspace =
            scope.isGroupChat && !cfg.allowDmInGroups ? scope.workspace : (trimmed(args.workspace) ?? scope.workspace);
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
          const scope = resolveScope({}, ctx, sessionKey ?? "openclaw-tool", cfg.allowDmInGroups);
          const workspace =
            scope.isGroupChat && !cfg.allowDmInGroups ? scope.workspace : (trimmed(args.workspace) ?? scope.workspace);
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
