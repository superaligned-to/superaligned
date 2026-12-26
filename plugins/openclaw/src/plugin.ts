import {
  type ApplyBatchRequest,
  type GraphDirection,
  type GraphSearchResponse,
  type GraphTraverseRequest,
  type GraphTraverseResponse,
  type LexicalSearchRequest,
  makeSuperalignedClient,
  type RecalledMemory,
  type RecallRequest,
  type RecallResult,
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
import { withCloudToken } from "./cloud.ts";
import { resolveConfig } from "./config.ts";
import { buildFlushPlan } from "./flush-plan.ts";
import type {
  OpenClawAfterToolCallEvent,
  OpenClawAgentEndEvent,
  OpenClawAgentToolResult,
  OpenClawCompactionEvent,
  OpenClawHookContext,
  OpenClawLlmOutputEvent,
  OpenClawMemoryCapability,
  OpenClawMemoryCorpusGetResult,
  OpenClawMemoryCorpusSearchResult,
  OpenClawMemoryCorpusSupplement,
  OpenClawMemoryFlushPlan,
  OpenClawMemoryFlushPlanInput,
  OpenClawMemoryItem,
  OpenClawMemoryPromptBuilder,
  OpenClawMemoryPromptSectionParams,
  OpenClawMessage,
  OpenClawPluginApi,
  OpenClawPluginEntry,
  OpenClawPluginToolContext,
  OpenClawPromptBuildEvent,
  OpenClawRuntimeConfig,
  OpenClawScopeFields,
  OpenClawSessionEndEvent,
  OpenClawToolDefinition,
  ResolvedSuperalignedConfig,
  SuperalignedPluginConfig,
} from "./types.ts";

export const PLUGIN_ID = "superaligned" as const;
export const PLUGIN_NAME = "Superaligned Memory" as const;
export const PLUGIN_KIND = "memory" as const;
export const PLUGIN_VERSION = "0.3.5" as const;

const TOOL_NAMES = [
  "superaligned_recall",
  "superaligned_search",
  "superaligned_traverse",
  "superaligned_apply",
] as const;

export interface CreateSuperalignedPluginOptions {
  readonly config?: SuperalignedPluginConfig;
  readonly env?: Readonly<Record<string, string | undefined>>;
  readonly fetch?: typeof globalThis.fetch;
}

interface ResolvedOpenClawScope {
  readonly isGroupChat: boolean;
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

const lastTurnMessages = (messages: readonly OpenClawMessage[]): OpenClawMessage[] => {
  const user = messages.findLast((m) => m.role === "user");
  const asst = messages.findLast((m) => m.role === "assistant");
  return messages.filter((m) => m === user || m === asst);
};

const sessionIdOf = (
  eventSessionId: string | undefined,
  ctx: OpenClawScopeFields | undefined,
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
  return (
    trimmed(source.peerId) ??
    trimmed(source.groupId) ??
    trimmed(source.conversationId) ??
    trimmed(source.nativeChannelId)
  );
};

const resolveScope = (
  event: OpenClawScopeFields,
  ctx: OpenClawScopeFields | undefined,
  fallbackSessionId: string,
  allowDmInGroups: boolean,
): ResolvedOpenClawScope => {
  const sessionKey = trimmed(event.sessionKey) ?? trimmed(ctx?.sessionKey);
  const scopeSession = sessionKey ?? trimmed(event.sessionId) ?? trimmed(ctx?.sessionId) ?? trimmed(fallbackSessionId);
  const agentId = trimmed(event.agentId) ?? trimmed(ctx?.agentId);
  const explicitChannel =
    trimmed(event.channel) ??
    trimmed(ctx?.channel) ??
    trimmed(event.channelId) ??
    trimmed(ctx?.channelId) ??
    trimmed(event.messageProvider) ??
    trimmed(ctx?.messageProvider) ??
    trimmed(event.messageChannel) ??
    trimmed(ctx?.messageChannel);
  const chatType = trimmed(event.chatType) ?? trimmed(ctx?.chatType);
  const explicitPeer = peerOf(event) ?? peerOf(ctx);

  const sessionMatch = scopeSession === undefined ? null : GROUP_SESSION_RE.exec(scopeSession);
  const hasGroupMarker = scopeSession !== undefined && GROUP_MARKER_RE.test(scopeSession);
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
      ? `openclaw:group:${channel ?? "default"}:${peer ?? fallbackSessionId}`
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
    isGroupChat,
    ...(workspace === undefined ? {} : { workspace }),
    captureFields,
  };
};

const pluginConfigFromRoot = (config: OpenClawRuntimeConfig | undefined): SuperalignedPluginConfig | undefined => {
  if (!isRecord(config) || !isRecord(config.plugins) || !isRecord(config.plugins.entries)) {
    return undefined;
  }
  const entry = config.plugins.entries[PLUGIN_ID];
  if (!isRecord(entry) || !isRecord(entry.config)) {
    return undefined;
  }
  return entry.config as SuperalignedPluginConfig;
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

const neutralizeMemoryTags = (text: string): string => text.replace(/<(\/?)(superaligned-memory)/gi, "[$1$2");

const formatMemoryBlock = (graph: string, items: readonly ContextItem[]): string | undefined => {
  const lines: string[] = [];
  for (const item of items) {
    const text = neutralizeMemoryTags(item.content.trim());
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

const buildPromptSectionLines = (
  cfg: ResolvedSuperalignedConfig,
  params?: OpenClawMemoryPromptSectionParams,
): string[] => {
  const available = params?.availableTools;
  const hasTool = (name: string): boolean => available === undefined || available.has(name);
  const toolLines: string[] = [];
  if (hasTool("superaligned_recall")) {
    toolLines.push(
      "Use superaligned_recall before answering questions about prior decisions, user preferences, or project history.",
    );
  }
  if (hasTool("superaligned_search")) {
    toolLines.push("Use superaligned_search for exact entity names, identifiers, error strings, or specific keywords.");
  }
  if (hasTool("superaligned_traverse")) {
    toolLines.push(
      "Use superaligned_traverse to inspect connected entities, decisions, and supporting or contradicting edges.",
    );
  }
  if (hasTool("superaligned_apply")) {
    toolLines.push(
      "Use superaligned_apply to record durable decisions, facts, preferences, or corrections without duplicating existing facts.",
    );
  }
  if (toolLines.length === 0) {
    return [];
  }
  return [
    `Superaligned persistent knowledge graph memory is active on graph "${cfg.graph}" (${cfg.mode} mode).`,
    ...toolLines,
  ];
};

const isAbortSignal = (value: unknown): value is AbortSignal =>
  value instanceof AbortSignal ||
  (isRecord(value) && typeof value.aborted === "boolean" && typeof value.addEventListener === "function");

const isCancelledError = (error: unknown, signal?: AbortSignal): boolean =>
  signal?.aborted === true || (isRecord(error) && error._tag === "CancelledError");

const isNotFoundError = (error: unknown): boolean => isRecord(error) && error._tag === "NotFound";

const readResponseDetail = async (response: Response): Promise<string> => {
  try {
    return (await response.text()).trim();
  } catch (readError) {
    return errorText(readError);
  }
};

const textToolResult = <TDetails>(text: string, details: TDetails): OpenClawAgentToolResult<TDetails> => ({
  content: [{ type: "text", text }],
  details,
});

const jsonToolResult = <TDetails>(details: TDetails): OpenClawAgentToolResult<TDetails> =>
  textToolResult(JSON.stringify(details, null, 2), details);

const unavailableToolResult = (
  toolName: string,
  error: unknown,
): OpenClawAgentToolResult<{ readonly unavailable: true; readonly error: string }> => {
  const message = errorText(error);
  return textToolResult(`${toolName} is unavailable: ${message}`, {
    unavailable: true,
    error: message,
  });
};

const requireParams = (toolName: string, raw: unknown): Record<string, unknown> => {
  if (!isRecord(raw)) {
    throw new Error(`${toolName} requires a parameters object`);
  }
  return raw;
};

const requireNonEmptyString = (toolName: string, field: string, raw: unknown): string => {
  const value = trimmed(raw);
  if (value === undefined) {
    throw new Error(`${toolName} requires a non-empty ${field}`);
  }
  return value;
};

const optionalString = (toolName: string, field: string, raw: unknown): string | undefined => {
  if (raw === undefined) {
    return undefined;
  }
  if (typeof raw !== "string") {
    throw new Error(`${toolName} ${field} must be a string`);
  }
  return trimmed(raw);
};

const optionalNonEmptyString = (toolName: string, field: string, raw: unknown): string | undefined => {
  if (raw === undefined) {
    return undefined;
  }
  const value = trimmed(raw);
  if (value === undefined) {
    throw new Error(`${toolName} ${field} must be a non-empty string`);
  }
  return value;
};

const optionalIntRange = (
  toolName: string,
  field: string,
  raw: unknown,
  min: number,
  max?: number,
): number | undefined => {
  if (raw === undefined) {
    return undefined;
  }
  if (typeof raw !== "number" || !Number.isInteger(raw) || raw < min || (max !== undefined && raw > max)) {
    const bound = max === undefined ? `>= ${min}` : `between ${min} and ${max}`;
    throw new Error(`${toolName} ${field} must be an integer ${bound}`);
  }
  return raw;
};

const optionalNumberRange = (
  toolName: string,
  field: string,
  raw: unknown,
  min: number,
  max: number,
): number | undefined => {
  if (raw === undefined) {
    return undefined;
  }
  if (typeof raw !== "number" || !Number.isFinite(raw) || raw < min || raw > max) {
    throw new Error(`${toolName} ${field} must be a number between ${min} and ${max}`);
  }
  return raw;
};

const optionalBoolean = (toolName: string, field: string, raw: unknown): boolean | undefined => {
  if (raw === undefined) {
    return undefined;
  }
  if (typeof raw !== "boolean") {
    throw new Error(`${toolName} ${field} must be a boolean`);
  }
  return raw;
};

const optionalNonEmptyStringArray = (toolName: string, field: string, raw: unknown): string[] | undefined => {
  if (raw === undefined) {
    return undefined;
  }
  if (!Array.isArray(raw)) {
    throw new Error(`${toolName} ${field} must be an array of non-empty strings`);
  }
  const out: string[] = [];
  for (const item of raw) {
    const value = trimmed(item);
    if (value === undefined) {
      throw new Error(`${toolName} ${field} items must be non-empty strings`);
    }
    out.push(value);
  }
  return out;
};

const optionalDirection = (toolName: string, raw: unknown): GraphDirection | undefined => {
  if (raw === undefined) {
    return undefined;
  }
  if (raw === "outgoing" || raw === "incoming" || raw === "both") {
    return raw;
  }
  throw new Error(`${toolName} direction must be "outgoing", "incoming", or "both"`);
};

const unpackToolArgs = (
  first: unknown,
  second?: unknown,
  third?: unknown,
): {
  readonly params: unknown;
  readonly signal?: AbortSignal;
  readonly legacyCtx?: OpenClawHookContext;
} => {
  if (typeof first === "string") {
    return {
      params: second,
      ...(isAbortSignal(third) ? { signal: third } : {}),
    };
  }
  return {
    params: first,
    ...(isRecord(second) ? { legacyCtx: second as OpenClawHookContext } : {}),
    ...(isAbortSignal(third) ? { signal: third } : {}),
  };
};

const mergeTrustedContext = (
  toolCtx: OpenClawPluginToolContext | undefined,
  legacyCtx: OpenClawHookContext | undefined,
  allowDmInGroups: boolean,
): OpenClawScopeFields | undefined => {
  if (toolCtx === undefined) {
    return legacyCtx;
  }
  if (legacyCtx === undefined) {
    return toolCtx;
  }
  const toolScope = resolveScope({}, toolCtx, "openclaw-tool", allowDmInGroups);
  if (toolScope.isGroupChat) {
    return toolCtx;
  }
  const merged: Record<string, unknown> = { ...legacyCtx, ...toolCtx };
  if (trimmed(toolCtx.sessionKey) !== undefined || trimmed(toolCtx.sessionId) !== undefined) {
    if (trimmed(toolCtx.sessionKey) === undefined) {
      delete merged.sessionKey;
    }
    if (trimmed(toolCtx.sessionId) === undefined) {
      delete merged.sessionId;
    }
  }
  return merged as OpenClawScopeFields;
};

const isNodeInWorkspace = (
  client: SuperalignedClient,
  graph: string,
  nodeId: string,
  requiredWorkspace: string,
  reqOpts?: { readonly signal?: AbortSignal },
  cache?: Map<string, Promise<boolean>>,
): Promise<boolean> => {
  const normalizedId = nodeId.trim();
  if (normalizedId.length === 0) {
    return Promise.resolve(false);
  }
  const cached = cache?.get(normalizedId);
  if (cached !== undefined) {
    return cached;
  }
  const lookup = (async (): Promise<boolean> => {
    try {
      const node = await runPromise(client.graphs.nodes.get(graph, normalizedId, reqOpts), reqOpts);
      return trimmed(node.properties?.workspace) === requiredWorkspace;
    } catch (error) {
      if (isCancelledError(error, reqOpts?.signal)) {
        throw error;
      }
      if (isNotFoundError(error)) {
        return false;
      }
      throw error;
    }
  })();
  cache?.set(normalizedId, lookup);
  return lookup;
};

const filterMemoriesByWorkspace = async (
  client: SuperalignedClient,
  graph: string,
  memories: readonly RecalledMemory[],
  requiredWorkspace: string,
  reqOpts?: { readonly signal?: AbortSignal },
): Promise<readonly RecalledMemory[]> => {
  if (memories.length === 0) {
    return [];
  }
  const workspaceCache = new Map<string, Promise<boolean>>();
  const checked = await Promise.all(
    memories.map(async (mem): Promise<RecalledMemory | undefined> => {
      if (mem.workspace !== undefined) {
        return mem.workspace.trim() === requiredWorkspace ? mem : undefined;
      }
      const allowed = await isNodeInWorkspace(client, graph, mem.id, requiredWorkspace, reqOpts, workspaceCache);
      return allowed ? mem : undefined;
    }),
  );
  return checked.filter((mem): mem is RecalledMemory => mem !== undefined);
};

const filterRecallResultByWorkspace = async (
  client: SuperalignedClient,
  graph: string,
  result: RecallResult,
  requiredWorkspace: string,
  reqOpts?: { readonly signal?: AbortSignal },
): Promise<RecallResult> => {
  if (result.memories === undefined) {
    return {
      ...result,
      context: "",
      includedMemories: [],
      memories: [],
    };
  }
  const filteredMemories = await filterMemoriesByWorkspace(client, graph, result.memories, requiredWorkspace, reqOpts);
  if (filteredMemories.length === result.memories.length) {
    return result;
  }
  const allowedIds = new Set(filteredMemories.map((mem) => mem.id));
  const includedMemories = result.includedMemories.filter((item) => allowedIds.has(item.id));
  const context = result.context.length === 0 ? "" : filteredMemories.map(formatRecalledMemory).join("\n");
  const filterScored = <T extends { readonly id: string }>(entries: readonly T[]): T[] =>
    entries.filter((entry) => allowedIds.has(entry.id));
  const trace =
    result.trace === undefined
      ? undefined
      : {
          ...(result.trace.lexical === undefined ? {} : { lexical: filterScored(result.trace.lexical) }),
          ...(result.trace.merged === undefined ? {} : { merged: filterScored(result.trace.merged) }),
          ...(result.trace.walk === undefined ? {} : { walk: filterScored(result.trace.walk) }),
          ...(result.trace.dropped === undefined ? {} : { dropped: result.trace.dropped }),
          ...(result.trace.ranked === undefined ? {} : { ranked: filterScored(result.trace.ranked) }),
          ...(result.trace.selected === undefined ? {} : { selected: filterScored(result.trace.selected) }),
        };
  return {
    ...result,
    context,
    includedMemories,
    memories: [...filteredMemories],
    ...(trace === undefined ? {} : { trace }),
  };
};

const filterSearchResultByWorkspace = (result: GraphSearchResponse, requiredWorkspace: string): GraphSearchResponse => {
  const filteredHits = result.hits.filter((hit) => {
    const ws = hit.node.properties?.workspace;
    return typeof ws === "string" && ws.trim() === requiredWorkspace;
  });
  if (filteredHits.length === result.hits.length) {
    return result;
  }
  return {
    ...result,
    hits: filteredHits,
  };
};

const emptyTraversalResult = (graph: string): GraphTraverseResponse => ({
  graph,
  revision: 0,
  as_of: new Date().toISOString(),
  hits: [],
  telemetry: {
    deepest_hop: 0,
    exhausted: true,
    nodes_visited: 0,
    edges_walked: 0,
    skipped_by_max_nodes: 0,
    capped_by_max_nodes: 0,
    stopped_by_max_edges: false,
    culled_by_score: [],
    evicted_by_beam: [],
  },
});

const assertSameGroupWorkspace = (label: string, value: unknown, requiredWorkspace: string): void => {
  if (value === undefined || value === null) {
    return;
  }
  if (typeof value !== "string" || value.trim() !== requiredWorkspace) {
    throw new Error(`superaligned_apply cannot target another workspace (${label}) from an isolated group chat`);
  }
};

interface BatchIdRef {
  readonly label: string;
  readonly id: string;
  readonly edge: boolean;
}

const isEdgeInWorkspace = async (
  client: SuperalignedClient,
  graph: string,
  edgeId: string,
  requiredWorkspace: string,
  reqOpts: { readonly signal?: AbortSignal } | undefined,
  cache: Map<string, Promise<boolean>>,
): Promise<boolean> => {
  const id = edgeId.trim();
  if (id.length === 0) {
    return false;
  }
  try {
    const edge = await runPromise(client.graphs.edges.get(graph, id, reqOpts), reqOpts);
    const ends = await Promise.all([
      isNodeInWorkspace(client, graph, edge.from, requiredWorkspace, reqOpts, cache),
      isNodeInWorkspace(client, graph, edge.to, requiredWorkspace, reqOpts, cache),
    ]);
    return ends[0] && ends[1];
  } catch (error) {
    if (isCancelledError(error, reqOpts?.signal)) {
      throw error;
    }
    if (isNotFoundError(error)) {
      return false;
    }
    throw error;
  }
};

const assertBatchRefsInGroupWorkspace = async (
  client: SuperalignedClient,
  graph: string,
  refs: readonly BatchIdRef[],
  requiredWorkspace: string,
  reqOpts?: { readonly signal?: AbortSignal },
): Promise<void> => {
  const cache = new Map<string, Promise<boolean>>();
  const checks = await Promise.all(
    refs.map((ref) =>
      ref.edge
        ? isEdgeInWorkspace(client, graph, ref.id, requiredWorkspace, reqOpts, cache)
        : isNodeInWorkspace(client, graph, ref.id, requiredWorkspace, reqOpts, cache),
    ),
  );
  const bad = refs.find((_ref, idx) => checks[idx] !== true);
  if (bad !== undefined) {
    throw new Error(
      `superaligned_apply cannot target ${bad.edge ? "edge" : "node"} ${bad.id} (${bad.label}) outside the workspace of an isolated group chat`,
    );
  }
};

const sanitizeBatchOperationsForGroup = (
  rawOperations: readonly unknown[],
  requiredWorkspace: string,
  trustedSessionKey: string | undefined,
): { readonly operations: Record<string, unknown>[]; readonly refs: BatchIdRef[] } => {
  const sanitized: Record<string, unknown>[] = [];
  const refs: BatchIdRef[] = [];
  const declared = new Set<string>();
  const isBatchRef = (id: string): boolean => declared.has(id) || (id.startsWith("$") && declared.has(id.slice(1)));
  const addRef = (label: string, val: unknown, edge: boolean, resolvesRefs: boolean): void => {
    if (val === undefined || val === null) {
      return;
    }
    if (typeof val !== "string") {
      throw new Error(`superaligned_apply ${label} must be a string`);
    }
    if (resolvesRefs && isBatchRef(val)) {
      return;
    }
    refs.push({ label, id: val, edge });
  };
  const addRefList = (label: string, val: unknown, resolvesRefs: boolean): void => {
    if (val === undefined || val === null) {
      return;
    }
    if (!Array.isArray(val)) {
      throw new Error(`superaligned_apply ${label} must be an array`);
    }
    val.forEach((item: unknown, i: number) => {
      addRef(`${label}[${i}]`, item, false, resolvesRefs);
    });
  };
  const addLinkRefs = (label: string, val: unknown): void => {
    if (val === undefined || val === null) {
      return;
    }
    if (!Array.isArray(val)) {
      throw new Error(`superaligned_apply ${label} must be an array`);
    }
    val.forEach((link: unknown, i: number) => {
      if (!isRecord(link)) {
        throw new Error(`superaligned_apply ${label}[${i}] must be an object`);
      }
      addRef(`${label}[${i}].targetId`, link.targetId, false, false);
    });
  };
  const declare = (val: unknown): void => {
    if (typeof val !== "string") {
      return;
    }
    const bare = val.startsWith("$") ? val.slice(1) : val;
    if (bare.length > 0) {
      declared.add(bare);
    }
  };
  for (let idx = 0; idx < rawOperations.length; idx += 1) {
    const entry = rawOperations[idx];
    if (!isRecord(entry)) {
      throw new Error("superaligned_apply operations entries must be objects");
    }
    const opName = trimmed(entry.op);
    const at = `operations[${idx}]`;
    switch (opName) {
      case "write":
        addRefList(`${at}.supersedes`, entry.supersedes, true);
        addRefList(`${at}.derived_from`, entry.derived_from, false);
        addLinkRefs(`${at}.links`, entry.links);
        break;
      case "retract":
      case "update_attributes":
        addRef(`${at}.target_id`, entry.target_id, false, false);
        break;
      case "add_links":
        addRef(`${at}.target_id`, entry.target_id, false, false);
        addLinkRefs(`${at}.links`, entry.links);
        break;
      case "update_lifecycle":
        addRef(`${at}.target_id`, entry.target_id, false, true);
        addRef(`${at}.superseded_by`, entry.superseded_by, false, true);
        break;
      case "set_node":
      case "close_node":
        addRef(`${at}.id`, entry.id, false, true);
        break;
      case "add_edge":
        addRef(`${at}.from`, entry.from, false, true);
        addRef(`${at}.to`, entry.to, false, true);
        break;
      case "set_edge":
        addRef(`${at}.id`, entry.id, true, false);
        addRef(`${at}.from`, entry.from, false, true);
        addRef(`${at}.to`, entry.to, false, true);
        break;
      case "close_edge":
        addRef(`${at}.id`, entry.id, true, false);
        break;
    }
    if (opName === "write" || opName === "add_node") {
      declare(entry.ref_id);
    }
    if (opName === "write") {
      if (isRecord(entry.structured_attributes)) {
        assertSameGroupWorkspace(
          `operations[${idx}].structured_attributes.workspace`,
          entry.structured_attributes.workspace,
          requiredWorkspace,
        );
      }
      const next: Record<string, unknown> = { ...entry, workspace: requiredWorkspace };
      if (trustedSessionKey !== undefined) {
        next.session_key = trustedSessionKey;
      } else {
        delete next.session_key;
      }
      sanitized.push(next);
      continue;
    }
    assertSameGroupWorkspace(`operations[${idx}].workspace`, entry.workspace, requiredWorkspace);
    if (isRecord(entry.properties)) {
      assertSameGroupWorkspace(
        `operations[${idx}].properties.workspace`,
        entry.properties.workspace,
        requiredWorkspace,
      );
    }
    if (isRecord(entry.patch)) {
      assertSameGroupWorkspace(`operations[${idx}].patch.workspace`, entry.patch.workspace, requiredWorkspace);
    }
    if (opName === "add_node") {
      const props: Record<string, unknown> = isRecord(entry.properties) ? entry.properties : {};
      sanitized.push({ ...entry, properties: { ...props, workspace: requiredWorkspace } });
      continue;
    }
    sanitized.push(entry);
  }
  return { operations: sanitized, refs };
};

export const createSuperalignedPlugin = (options?: CreateSuperalignedPluginOptions): OpenClawPluginEntry => ({
  id: PLUGIN_ID,
  name: PLUGIN_NAME,
  kind: PLUGIN_KIND,
  register(api: OpenClawPluginApi): void {
    const cfg = resolveConfig(api.pluginConfig ?? pluginConfigFromRoot(api.config) ?? options?.config, options?.env);
    const fetchImpl = options?.fetch ?? globalThis.fetch;
    const cloudFetch = withCloudToken(fetchImpl);
    const hookToken = cfg.aclpToken ?? cfg.token;

    let clientPromise: Promise<SuperalignedClient> | undefined;
    const getClient = (): Promise<SuperalignedClient> => {
      if (clientPromise === undefined) {
        clientPromise = runPromise(
          makeSuperalignedClient({
            baseUrl: cfg.url,
            timeoutMs: cfg.timeoutMs,
            ...(cfg.token === undefined ? { fetch: cloudFetch } : { bearer: cfg.token, fetch: fetchImpl }),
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
        const send = hookToken === undefined ? cloudFetch : fetchImpl;
        const response = await send(aclpHookUrl(event), {
          method: "POST",
          headers,
          body: JSON.stringify(payload),
          signal: AbortSignal.timeout(cfg.timeoutMs),
        });
        if (!response.ok) {
          const detail = await readResponseDetail(response);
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
        readonly strictWorkspace?: boolean;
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
        const strictWorkspace = opts?.strictWorkspace ?? (opts?.requireWorkspace === undefined ? undefined : true);
        const request: RecallRequest = {
          prompt,
          sessionKey: sessionId,
          limit,
          withMemories: true,
          includeSource: false,
          ...(workspace === undefined ? {} : { workspace }),
          ...(strictWorkspace === undefined ? {} : { strictWorkspace }),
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
        const memories =
          required === undefined
            ? result.memories
            : await filterMemoriesByWorkspace(client, targetGraph, result.memories, required);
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

    const promptBuilder: OpenClawMemoryPromptBuilder = (params?: OpenClawMemoryPromptSectionParams): string[] =>
      buildPromptSectionLines(cfg, params);

    if (cfg.mode === "exclusive") {
      const capability: OpenClawMemoryCapability = {
        id: PLUGIN_ID,
        recallToolNames: ["superaligned_recall", "superaligned_search", "superaligned_traverse"],
        deterministicRecallToolName: "superaligned_search",
        promptBuilder,
        flushPlanResolver: (input: OpenClawMemoryFlushPlanInput): OpenClawMemoryFlushPlan | null =>
          cfg.flush === "off" ? null : buildFlushPlan(input),
        runtime: {
          resolveMemoryBackendConfig: () => ({ backend: "builtin" as const }),
          getMemorySearchManager: async () => ({
            manager: null,
            error: "Superaligned manages memory via hooks and superaligned_* tools.",
          }),
          closeMemorySearchManager: async () => undefined,
          closeAllMemorySearchManagers: async () => undefined,
        },
      };
      api.registerMemoryCapability?.(capability);
    } else {
      api.registerMemoryPromptSupplement?.(promptBuilder);
      const corpusSupplement: OpenClawMemoryCorpusSupplement = {
        search: async (params): Promise<OpenClawMemoryCorpusSearchResult[]> => {
          if (!isRecord(params)) {
            return [];
          }
          const query = trimmed(params.query);
          if (query === undefined) {
            return [];
          }
          const maxResults =
            typeof params.maxResults === "number" && Number.isInteger(params.maxResults) && params.maxResults >= 1
              ? Math.min(params.maxResults, 50)
              : cfg.recallLimit;
          const agentSessionKey = trimmed(params.agentSessionKey);
          const agentId = trimmed(params.agentId);
          const scope = resolveScope(
            {
              ...(agentSessionKey === undefined ? {} : { sessionKey: agentSessionKey }),
              ...(agentId === undefined ? {} : { agentId }),
            },
            undefined,
            agentSessionKey ?? "openclaw-corpus",
            cfg.allowDmInGroups,
          );
          const items = await safeRecall(query, agentSessionKey ?? "openclaw-corpus", {
            limit: maxResults,
            skipFiller: false,
            ...(scope.workspace === undefined ? {} : { workspace: scope.workspace }),
            ...(scope.isGroupChat && !cfg.allowDmInGroups && scope.workspace !== undefined
              ? { requireWorkspace: scope.workspace, strictWorkspace: true }
              : {}),
          });
          return items.map((item, idx) => ({
            corpus: PLUGIN_ID,
            path: item.id !== undefined ? `superaligned:${cfg.graph}/${item.id}` : `superaligned:${cfg.graph}/${idx}`,
            score: Number((1 / (idx + 1)).toFixed(4)),
            snippet: item.content,
            ...(item.id === undefined ? {} : { id: item.id }),
            source: `superaligned:${cfg.graph}`,
          }));
        },
        get: async (params): Promise<OpenClawMemoryCorpusGetResult | null> => {
          if (!isRecord(params)) {
            return null;
          }
          const lookup = trimmed(params.lookup);
          if (lookup === undefined) {
            return null;
          }
          let nodeId = lookup;
          if (lookup.startsWith("superaligned:")) {
            const prefix = `superaligned:${cfg.graph}/`;
            if (!lookup.startsWith(prefix)) {
              return null;
            }
            const rest = lookup.slice(prefix.length).trim();
            if (rest.length === 0) {
              return null;
            }
            nodeId = rest;
          }
          const agentSessionKey = trimmed(params.agentSessionKey);
          const agentId = trimmed(params.agentId);
          const scope = resolveScope(
            {
              ...(agentSessionKey === undefined ? {} : { sessionKey: agentSessionKey }),
              ...(agentId === undefined ? {} : { agentId }),
            },
            undefined,
            agentSessionKey ?? "openclaw-corpus",
            cfg.allowDmInGroups,
          );
          try {
            const client = await getClient();
            const node = await runPromise(client.graphs.nodes.get(cfg.graph, nodeId));
            if (scope.isGroupChat && !cfg.allowDmInGroups && scope.workspace !== undefined) {
              const ws = typeof node.properties?.workspace === "string" ? node.properties.workspace.trim() : undefined;
              if (ws !== scope.workspace) {
                return null;
              }
            }
            const fullText =
              node.content ??
              (typeof node.properties?.content === "string"
                ? node.properties.content
                : JSON.stringify(node.properties));
            const lines = fullText.split("\n");
            const fromLine =
              typeof params.fromLine === "number" && Number.isInteger(params.fromLine) && params.fromLine >= 1
                ? params.fromLine
                : 1;
            const lineCountLimit =
              typeof params.lineCount === "number" && Number.isInteger(params.lineCount) && params.lineCount >= 1
                ? params.lineCount
                : undefined;
            const startIdx = fromLine - 1;
            const sliced =
              lineCountLimit === undefined ? lines.slice(startIdx) : lines.slice(startIdx, startIdx + lineCountLimit);
            return {
              corpus: PLUGIN_ID,
              path: `superaligned:${cfg.graph}/${node.id}`,
              kind: node.type,
              content: sliced.join("\n"),
              fromLine,
              lineCount: sliced.length,
              id: node.id,
            };
          } catch (error) {
            if (!isRecord(error) || error._tag !== "NotFound") {
              warn(api, "corpus get failed", error);
            }
            return null;
          }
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
            ? { requireWorkspace: scope.workspace, strictWorkspace: true }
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
        ...(event.messages === undefined ? {} : { messages: lastTurnMessages(event.messages) }),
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
        ...(event.messages === undefined ? {} : { messages: lastTurnMessages(event.messages) }),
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

    const createTools = (toolCtx?: OpenClawPluginToolContext): readonly OpenClawToolDefinition[] => {
      const resolveEffectiveScope = (legacyCtx?: OpenClawHookContext, paramSessionKey?: string) => {
        const effectiveCtx = mergeTrustedContext(toolCtx, legacyCtx, cfg.allowDmInGroups);
        const ctxFallbackSessionId = sessionIdOf(undefined, effectiveCtx);
        const ctxSessionKey = trimmed(effectiveCtx?.sessionKey) ?? trimmed(effectiveCtx?.sessionId);
        let scope = resolveScope({}, effectiveCtx, ctxFallbackSessionId ?? "openclaw-tool", cfg.allowDmInGroups);
        if (!scope.isGroupChat && ctxSessionKey === undefined && paramSessionKey !== undefined) {
          scope = resolveScope({ sessionKey: paramSessionKey }, effectiveCtx, paramSessionKey, cfg.allowDmInGroups);
        }
        return { scope, ctxSessionKey };
      };

      const factoryScope = resolveScope(
        {},
        toolCtx,
        sessionIdOf(undefined, toolCtx) ?? "openclaw-tool",
        cfg.allowDmInGroups,
      );

      return [
        {
          name: "superaligned_recall",
          label: "Superaligned Recall",
          description:
            "Recall token-budgeted memories from the Superaligned knowledge graph for a prompt. Call before answering questions about past decisions, preferences, project conventions, or historical context.",
          parameters: {
            type: "object",
            additionalProperties: false,
            required: ["prompt"],
            properties: {
              prompt: { type: "string", minLength: 1 },
              graph: { type: "string", minLength: 1 },
              limit: { type: "integer", minimum: 1, maximum: 50 },
              workspace: { type: "string" },
              sessionKey: { type: "string" },
              principal: { type: "string" },
              minRelevance: { type: "number", minimum: 0, maximum: 1 },
              strictWorkspace: { type: "boolean" },
              asOf: { type: "string" },
              budgetTokens: { type: "integer", minimum: 1 },
              includeArchived: { type: "boolean" },
              includeCandidates: { type: "boolean" },
              includeSource: { type: "boolean" },
              includeContext: { type: "boolean" },
              trace: { type: "boolean" },
            },
          },
          execute: async (first: unknown, second?: unknown, third?: unknown, _fourth?: unknown) => {
            const { params: rawParams, signal, legacyCtx } = unpackToolArgs(first, second, third);
            const params = requireParams("superaligned_recall", rawParams);
            const prompt = requireNonEmptyString("superaligned_recall", "prompt", params.prompt);
            const paramGraph = optionalNonEmptyString("superaligned_recall", "graph", params.graph);
            const limit = optionalIntRange("superaligned_recall", "limit", params.limit, 1, 50) ?? cfg.recallLimit;
            const paramWorkspace = optionalString("superaligned_recall", "workspace", params.workspace);
            const paramSessionKey = optionalString("superaligned_recall", "sessionKey", params.sessionKey);
            const principal = optionalString("superaligned_recall", "principal", params.principal);
            const minRelevance = optionalNumberRange("superaligned_recall", "minRelevance", params.minRelevance, 0, 1);
            const paramStrictWorkspace = optionalBoolean(
              "superaligned_recall",
              "strictWorkspace",
              params.strictWorkspace,
            );
            const asOf = optionalString("superaligned_recall", "asOf", params.asOf);
            const budgetTokens = optionalIntRange("superaligned_recall", "budgetTokens", params.budgetTokens, 1);
            const includeArchived = optionalBoolean("superaligned_recall", "includeArchived", params.includeArchived);
            const includeCandidates = optionalBoolean(
              "superaligned_recall",
              "includeCandidates",
              params.includeCandidates,
            );
            const paramIncludeSource = optionalBoolean("superaligned_recall", "includeSource", params.includeSource);
            const includeContext = optionalBoolean("superaligned_recall", "includeContext", params.includeContext);
            const trace = optionalBoolean("superaligned_recall", "trace", params.trace);

            const { scope, ctxSessionKey } = resolveEffectiveScope(legacyCtx, paramSessionKey);
            const isolated = scope.isGroupChat && !cfg.allowDmInGroups;
            const graph = isolated ? cfg.graph : (paramGraph ?? cfg.graph);
            const sessionKey = isolated ? ctxSessionKey : (paramSessionKey ?? ctxSessionKey);
            const workspace = isolated ? scope.workspace : (paramWorkspace ?? scope.workspace);
            const strictWorkspace = isolated ? true : paramStrictWorkspace;
            const includeSource = isolated ? false : paramIncludeSource;

            const request: RecallRequest = {
              prompt,
              limit,
              withMemories: true,
              ...(sessionKey === undefined ? {} : { sessionKey }),
              ...(workspace === undefined ? {} : { workspace }),
              ...(principal === undefined ? {} : { principal }),
              ...(minRelevance === undefined ? {} : { minRelevance }),
              ...(strictWorkspace === undefined ? {} : { strictWorkspace }),
              ...(asOf === undefined ? {} : { asOf }),
              ...(budgetTokens === undefined ? {} : { budgetTokens }),
              ...(includeArchived === undefined ? {} : { includeArchived }),
              ...(includeCandidates === undefined ? {} : { includeCandidates }),
              ...(includeSource === undefined ? {} : { includeSource }),
              ...(includeContext === undefined ? {} : { includeContext }),
              ...(trace === undefined ? {} : { trace, fullTrace: trace }),
            };

            const reqOpts = signal === undefined ? undefined : { signal };
            try {
              const client = await getClient();
              const rawResult = await runPromise(client.graphs.recall(graph, request, reqOpts), reqOpts);
              const result =
                isolated && scope.workspace !== undefined
                  ? await filterRecallResultByWorkspace(client, graph, rawResult, scope.workspace, reqOpts)
                  : rawResult;
              return jsonToolResult(result);
            } catch (error) {
              if (isCancelledError(error, signal)) {
                throw error;
              }
              warn(api, "superaligned_recall failed", error);
              return unavailableToolResult("superaligned_recall", error);
            }
          },
        },
        {
          name: "superaligned_search",
          label: "Superaligned Search",
          description:
            "Run BM25 lexical search over nodes in a Superaligned graph. Use when looking up exact entity names, identifiers, error strings, or specific keywords in the graph.",
          parameters: {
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
          execute: async (first: unknown, second?: unknown, third?: unknown, _fourth?: unknown) => {
            const { params: rawParams, signal, legacyCtx } = unpackToolArgs(first, second, third);
            const params = requireParams("superaligned_search", rawParams);
            const text = requireNonEmptyString("superaligned_search", "text", params.text);
            const paramGraph = optionalNonEmptyString("superaligned_search", "graph", params.graph);
            const limit = optionalIntRange("superaligned_search", "limit", params.limit, 1, 1000);
            const asOf = optionalString("superaligned_search", "asOf", params.asOf);
            const revision = optionalIntRange("superaligned_search", "revision", params.revision, 0);

            const scope =
              factoryScope.isGroupChat || legacyCtx === undefined
                ? factoryScope
                : resolveEffectiveScope(legacyCtx).scope;
            const isolated = scope.isGroupChat && !cfg.allowDmInGroups;
            const graph = isolated ? cfg.graph : (paramGraph ?? cfg.graph);

            const request: LexicalSearchRequest = {
              text,
              ...(limit === undefined ? {} : { limit }),
              ...(asOf === undefined ? {} : { as_of: asOf }),
              ...(revision === undefined ? {} : { revision }),
            };

            const reqOpts = signal === undefined ? undefined : { signal };
            try {
              const client = await getClient();
              const rawResult = await runPromise(client.graphs.search.lexical(graph, request, reqOpts), reqOpts);
              const result =
                isolated && scope.workspace !== undefined
                  ? filterSearchResultByWorkspace(rawResult, scope.workspace)
                  : rawResult;
              return jsonToolResult(result);
            } catch (error) {
              if (isCancelledError(error, signal)) {
                throw error;
              }
              warn(api, "superaligned_search failed", error);
              return unavailableToolResult("superaligned_search", error);
            }
          },
        },
        {
          name: "superaligned_traverse",
          label: "Superaligned Traverse",
          description:
            "Walk edges from one or more seed node IDs in a Superaligned graph. Use after recall or lexical search to inspect connected entities, decisions, and supporting or contradicting edges.",
          parameters: {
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
          execute: async (first: unknown, second?: unknown, third?: unknown, _fourth?: unknown) => {
            const { params: rawParams, signal, legacyCtx } = unpackToolArgs(first, second, third);
            const params = requireParams("superaligned_traverse", rawParams);
            const seeds = optionalNonEmptyStringArray("superaligned_traverse", "seeds", params.seeds);
            if (seeds === undefined || seeds.length === 0) {
              throw new Error("superaligned_traverse requires at least one seed node ID");
            }
            const paramGraph = optionalNonEmptyString("superaligned_traverse", "graph", params.graph);
            const edgeTypes = optionalNonEmptyStringArray("superaligned_traverse", "edgeTypes", params.edgeTypes);
            const direction = optionalDirection("superaligned_traverse", params.direction);
            const maxHops = optionalIntRange("superaligned_traverse", "maxHops", params.maxHops, 0);
            const maxNodes = optionalIntRange("superaligned_traverse", "maxNodes", params.maxNodes, 1);

            const scope =
              factoryScope.isGroupChat || legacyCtx === undefined
                ? factoryScope
                : resolveEffectiveScope(legacyCtx).scope;
            const isolated = scope.isGroupChat && !cfg.allowDmInGroups;
            const graph = isolated ? cfg.graph : (paramGraph ?? cfg.graph);

            const request: GraphTraverseRequest = {
              seeds,
              ...(edgeTypes === undefined ? {} : { edge_types: edgeTypes }),
              ...(direction === undefined ? {} : { direction }),
              ...(maxHops === undefined ? {} : { max_hops: maxHops }),
              ...(maxNodes === undefined ? {} : { max_nodes: maxNodes }),
            };

            const reqOpts = signal === undefined ? undefined : { signal };
            try {
              const client = await getClient();
              if (isolated && scope.workspace !== undefined) {
                const requiredWorkspace = scope.workspace;
                const workspaceCache = new Map<string, Promise<boolean>>();
                const seedChecks = await Promise.all(
                  seeds.map((seed) =>
                    isNodeInWorkspace(client, graph, seed, requiredWorkspace, reqOpts, workspaceCache),
                  ),
                );
                const validSeeds = seeds.filter((_seed, idx) => seedChecks[idx] === true);
                if (validSeeds.length === 0) {
                  return jsonToolResult(emptyTraversalResult(graph));
                }
                const rawResult = await runPromise(
                  client.graphs.traverse(graph, { ...request, seeds: validSeeds }, reqOpts),
                  reqOpts,
                );
                const hitChecks = await Promise.all(
                  rawResult.hits.map((hit) =>
                    isNodeInWorkspace(client, graph, hit.id, requiredWorkspace, reqOpts, workspaceCache),
                  ),
                );
                const filteredHits = rawResult.hits.filter((_hit, idx) => hitChecks[idx] === true);
                const result =
                  filteredHits.length === rawResult.hits.length ? rawResult : { ...rawResult, hits: filteredHits };
                return jsonToolResult(result);
              }
              const result = await runPromise(client.graphs.traverse(graph, request, reqOpts), reqOpts);
              return jsonToolResult(result);
            } catch (error) {
              if (isCancelledError(error, signal)) {
                throw error;
              }
              warn(api, "superaligned_traverse failed", error);
              return unavailableToolResult("superaligned_traverse", error);
            }
          },
        },
        {
          name: "superaligned_apply",
          label: "Superaligned Apply",
          description:
            "Apply an atomic batch of graph operations or write a durable memory fact to Superaligned. Use to persist durable decisions, facts, preferences, commitments, or corrections. Search first and supersede or update instead of duplicating.",
          parameters: {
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
          execute: async (first: unknown, second?: unknown, third?: unknown, _fourth?: unknown) => {
            const { params: rawParams, signal, legacyCtx } = unpackToolArgs(first, second, third);
            const params = requireParams("superaligned_apply", rawParams);
            const paramGraph = optionalNonEmptyString("superaligned_apply", "graph", params.graph);
            const paramSessionKey = optionalString("superaligned_apply", "sessionKey", params.sessionKey);
            const paramWorkspace = optionalString("superaligned_apply", "workspace", params.workspace);
            const idempotencyKey = optionalString("superaligned_apply", "idempotencyKey", params.idempotencyKey);

            const { scope, ctxSessionKey } = resolveEffectiveScope(legacyCtx, paramSessionKey);
            const isolated = scope.isGroupChat && !cfg.allowDmInGroups;
            const graph = isolated ? cfg.graph : (paramGraph ?? cfg.graph);
            const sessionKey = isolated ? ctxSessionKey : (paramSessionKey ?? ctxSessionKey);
            const reqOpts = signal === undefined ? undefined : { signal };

            if (params.operations !== undefined) {
              if (!Array.isArray(params.operations)) {
                throw new Error("superaligned_apply operations must be a non-empty array of objects");
              }
              if (params.operations.length === 0) {
                throw new Error("superaligned_apply operations must be non-empty");
              }
              const operations: Record<string, unknown>[] = [];
              const groupWorkspace = isolated ? scope.workspace : undefined;
              const refs: BatchIdRef[] = [];
              if (groupWorkspace !== undefined) {
                const res = sanitizeBatchOperationsForGroup(params.operations, groupWorkspace, sessionKey);
                operations.push(...res.operations);
                refs.push(...res.refs);
              } else {
                for (const entry of params.operations) {
                  if (!isRecord(entry)) {
                    throw new Error("superaligned_apply operations entries must be objects");
                  }
                  operations.push(entry);
                }
              }

              const batch: ApplyBatchRequest = {
                operations,
                ...(sessionKey === undefined ? {} : { session_key: sessionKey }),
                ...(idempotencyKey === undefined ? {} : { idempotency_key: idempotencyKey }),
              };
              try {
                const client = await getClient();
                if (groupWorkspace !== undefined && refs.length > 0) {
                  await assertBatchRefsInGroupWorkspace(client, graph, refs, groupWorkspace, reqOpts);
                }
                const result = await runPromise(client.graphs.apply(graph, batch, reqOpts), reqOpts);
                return jsonToolResult(result);
              } catch (error) {
                if (isCancelledError(error, signal)) {
                  throw error;
                }
                warn(api, "superaligned_apply failed", error);
                throw new Error(`superaligned_apply failed: ${errorText(error)}`, { cause: error });
              }
            }

            if (params.content === undefined) {
              throw new Error("superaligned_apply requires either operations or content");
            }
            const content = requireNonEmptyString("superaligned_apply", "content", params.content);
            const category = optionalNonEmptyString("superaligned_apply", "category", params.category);
            const entityRef = optionalString("superaligned_apply", "entityRef", params.entityRef);
            const workspace = isolated ? scope.workspace : (paramWorkspace ?? scope.workspace);

            try {
              const client = await getClient();
              const result = await applyFact(
                client,
                {
                  graph,
                  content,
                  ...(category === undefined ? {} : { category }),
                  ...(sessionKey === undefined ? {} : { sessionKey }),
                  ...(workspace === undefined ? {} : { workspace }),
                  ...(entityRef === undefined ? {} : { entityRef }),
                  ...(idempotencyKey === undefined ? {} : { idempotencyKey }),
                },
                reqOpts,
              );
              return jsonToolResult(result);
            } catch (error) {
              if (isCancelledError(error, signal)) {
                throw error;
              }
              warn(api, "superaligned_apply failed", error);
              throw new Error(`superaligned_apply failed: ${errorText(error)}`, { cause: error });
            }
          },
        },
      ];
    };

    api.registerTool?.((toolCtx) => createTools(toolCtx), { names: TOOL_NAMES });
  },
});
