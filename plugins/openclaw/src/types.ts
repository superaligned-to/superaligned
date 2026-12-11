export type OpenClawMemoryMode = "exclusive" | "companion";

export type OpenClawFlushMode = "file" | "off";

export interface SuperalignedPluginConfig {
  readonly url?: string;
  readonly aclpUrl?: string;
  readonly graph?: string;
  readonly token?: string;
  readonly aclpToken?: string;
  readonly allowDmInGroups?: boolean;
  readonly mode?: OpenClawMemoryMode;
  readonly flush?: OpenClawFlushMode;
  readonly recallLimit?: number;
  readonly timeoutMs?: number;
}

export interface ResolvedSuperalignedConfig {
  readonly url: string;
  readonly aclpUrl: string;
  readonly graph: string;
  readonly token?: string;
  readonly aclpToken?: string;
  readonly allowDmInGroups: boolean;
  readonly mode: OpenClawMemoryMode;
  readonly flush: OpenClawFlushMode;
  readonly recallLimit: number;
  readonly timeoutMs: number;
}

export interface OpenClawScopeFields {
  readonly sessionId?: string;
  readonly sessionKey?: string;
  readonly agentId?: string;
  readonly channel?: string;
  readonly channelId?: string;
  readonly messageChannel?: string;
  readonly messageProvider?: string;
  readonly chatType?: string;
  readonly isGroup?: boolean;
  readonly peer?: string | { readonly id?: string };
  readonly peerId?: string;
  readonly groupId?: string;
  readonly conversationId?: string;
  readonly nativeChannelId?: string;
  readonly workspace?: string;
  readonly workspaceDir?: string;
  readonly repo?: string;
  readonly cwd?: string;
}

export interface OpenClawPluginToolContext extends OpenClawScopeFields {
  readonly sandboxed?: boolean;
  readonly agentAccountId?: string;
  readonly requesterSenderId?: string;
}

export interface OpenClawHookContext extends OpenClawScopeFields {}

export interface OpenClawPromptBuildEvent extends OpenClawScopeFields {
  readonly prompt?: string;
}

export interface OpenClawPromptBuildResult {
  readonly prependContext?: string;
  readonly appendSystemContext?: string;
}

export interface OpenClawMessage {
  readonly role?: string;
  readonly content?: unknown;
}

export interface OpenClawAfterToolCallEvent extends OpenClawScopeFields {
  readonly toolName?: string;
  readonly toolCallId?: string;
  readonly params?: unknown;
  readonly result?: unknown;
  readonly error?: string;
  readonly durationMs?: number;
}

export interface OpenClawLlmUsage {
  readonly input?: number;
  readonly output?: number;
  readonly cacheRead?: number;
  readonly cacheWrite?: number;
}

export interface OpenClawLlmOutputEvent extends OpenClawScopeFields {
  readonly response?: string;
  readonly assistantMessage?: string;
  readonly assistant_message?: string;
  readonly text?: string;
  readonly assistantTexts?: readonly string[];
  readonly output?: unknown;
  readonly messages?: readonly OpenClawMessage[];
  readonly model?: string | { readonly name?: string; readonly provider?: string };
  readonly provider?: string;
  readonly usage?: OpenClawLlmUsage;
}

export interface OpenClawAgentEndEvent extends OpenClawScopeFields {
  readonly prompt?: string;
  readonly userMessage?: string;
  readonly response?: string;
  readonly assistantMessage?: string;
  readonly messages?: readonly OpenClawMessage[];
  readonly status?: string;
}

export interface OpenClawCompactionEvent extends OpenClawScopeFields {
  readonly reason?: string;
  readonly trigger?: string;
}

export interface OpenClawSessionEndEvent extends OpenClawScopeFields {
  readonly reason?: string;
}

export interface OpenClawHookEventMap {
  readonly before_prompt_build: (
    event: OpenClawPromptBuildEvent,
    ctx?: OpenClawHookContext,
  ) => Promise<OpenClawPromptBuildResult | undefined> | OpenClawPromptBuildResult | undefined;
  readonly after_tool_call: (event: OpenClawAfterToolCallEvent, ctx?: OpenClawHookContext) => Promise<void> | void;
  readonly llm_output: (event: OpenClawLlmOutputEvent, ctx?: OpenClawHookContext) => Promise<void> | void;
  readonly agent_end: (event: OpenClawAgentEndEvent, ctx?: OpenClawHookContext) => Promise<void> | void;
  readonly before_compaction: (event: OpenClawCompactionEvent, ctx?: OpenClawHookContext) => Promise<void> | void;
  readonly session_end: (event: OpenClawSessionEndEvent, ctx?: OpenClawHookContext) => Promise<void> | void;
}

export type OpenClawMemoryCitationsMode = "auto" | "on" | "off";

export interface OpenClawMemoryPromptSectionParams {
  readonly availableTools: ReadonlySet<string>;
  readonly citationsMode?: OpenClawMemoryCitationsMode;
  readonly agentId?: string;
  readonly agentSessionKey?: string;
  readonly sandboxed?: boolean;
  readonly projectKey?: string;
}

export type OpenClawMemoryPromptBuilder = (params?: OpenClawMemoryPromptSectionParams) => string[];

export interface OpenClawMemoryFlushSettings {
  readonly enabled?: boolean;
  readonly softThresholdTokens?: number;
  readonly forceFlushTranscriptBytes?: number;
  readonly model?: string;
  readonly prompt?: string;
  readonly systemPrompt?: string;
}

export interface OpenClawCompactionSettings {
  readonly reserveTokensFloor?: number;
  readonly memoryFlush?: OpenClawMemoryFlushSettings;
}

export interface OpenClawAgentDefaults {
  readonly userTimezone?: string;
  readonly compaction?: OpenClawCompactionSettings;
}

export interface OpenClawPluginEntryConfig {
  readonly enabled?: boolean;
  readonly config?: SuperalignedPluginConfig;
}

export interface OpenClawRuntimeConfig {
  readonly agents?: {
    readonly defaults?: OpenClawAgentDefaults;
  };
  readonly plugins?: {
    readonly enabled?: boolean;
    readonly slots?: {
      readonly memory?: string;
    };
    readonly entries?: Readonly<Record<string, OpenClawPluginEntryConfig>>;
  };
}

export interface OpenClawMemoryFlushPlanInput {
  readonly cfg?: OpenClawRuntimeConfig;
  readonly nowMs?: number;
}

export interface OpenClawMemoryFlushPlan {
  readonly softThresholdTokens: number;
  readonly forceFlushTranscriptBytes: number;
  readonly reserveTokensFloor: number;
  readonly model?: string;
  readonly prompt: string;
  readonly systemPrompt: string;
  readonly relativePath: string;
}

export type OpenClawMemoryFlushPlanResolver = (input: OpenClawMemoryFlushPlanInput) => OpenClawMemoryFlushPlan | null;

export interface OpenClawMemoryItem {
  readonly id?: string;
  readonly content: string;
}

export interface OpenClawMemoryBackendConfig {
  readonly backend: "builtin";
}

export interface OpenClawMemorySearchManagerResult {
  readonly manager: null;
  readonly error?: string;
}

export interface OpenClawMemoryRuntime {
  readonly getMemorySearchManager: (params: {
    readonly cfg: OpenClawRuntimeConfig;
    readonly agentId: string;
    readonly purpose?: "default" | "status" | "cli";
    readonly inspectSources?: boolean;
  }) => Promise<OpenClawMemorySearchManagerResult>;
  readonly resolveMemoryBackendConfig: (params: {
    readonly cfg: OpenClawRuntimeConfig;
    readonly agentId: string;
  }) => OpenClawMemoryBackendConfig;
  readonly closeMemorySearchManager?: (params: {
    readonly cfg: OpenClawRuntimeConfig;
    readonly agentId: string;
  }) => Promise<void>;
  readonly closeAllMemorySearchManagers?: () => Promise<void>;
}

export interface OpenClawMemoryCapability {
  readonly id?: string;
  readonly promptBuilder: OpenClawMemoryPromptBuilder;
  readonly flushPlanResolver: OpenClawMemoryFlushPlanResolver;
  readonly runtime: OpenClawMemoryRuntime;
  readonly recallToolNames?: readonly string[];
  readonly deterministicRecallToolName?: string;
}

export interface OpenClawMemoryCorpusSearchResult {
  readonly corpus: string;
  readonly path: string;
  readonly title?: string;
  readonly kind?: string;
  readonly score: number;
  readonly snippet: string;
  readonly id?: string;
  readonly source?: string;
}

export interface OpenClawMemoryCorpusGetResult {
  readonly corpus: string;
  readonly path: string;
  readonly title?: string;
  readonly kind?: string;
  readonly content: string;
  readonly fromLine: number;
  readonly lineCount: number;
  readonly id?: string;
}

export interface OpenClawMemoryCorpusSupplement {
  readonly search: (params: {
    readonly query: string;
    readonly maxResults?: number;
    readonly agentId?: string;
    readonly agentSessionKey?: string;
    readonly sandboxed?: boolean;
  }) => Promise<OpenClawMemoryCorpusSearchResult[]>;
  readonly get: (params: {
    readonly lookup: string;
    readonly fromLine?: number;
    readonly lineCount?: number;
    readonly agentId?: string;
    readonly agentSessionKey?: string;
    readonly sandboxed?: boolean;
  }) => Promise<OpenClawMemoryCorpusGetResult | null>;
}

export interface OpenClawAgentToolTextBlock {
  readonly type: "text";
  readonly text: string;
}

export interface OpenClawAgentToolResult<TDetails = unknown> {
  readonly content: readonly OpenClawAgentToolTextBlock[];
  readonly details: TDetails;
}

export interface OpenClawToolExecute<TDetails = unknown> {
  (
    toolCallId: string,
    params: Readonly<Record<string, unknown>>,
    signal?: AbortSignal,
    onUpdate?: unknown,
  ): Promise<OpenClawAgentToolResult<TDetails>>;
  (
    params: Readonly<Record<string, unknown>>,
    legacyCtx?: OpenClawHookContext,
    signal?: AbortSignal,
  ): Promise<OpenClawAgentToolResult<TDetails>>;
}

export interface OpenClawToolDefinition<TDetails = unknown> {
  readonly name: string;
  readonly label: string;
  readonly description: string;
  readonly parameters: Readonly<Record<string, unknown>>;
  readonly execute: OpenClawToolExecute<TDetails>;
}

export type OpenClawPluginToolFactory = (
  ctx: OpenClawPluginToolContext,
) => OpenClawToolDefinition | readonly OpenClawToolDefinition[] | null | undefined;

export interface OpenClawPluginToolOptions {
  readonly name?: string;
  readonly names?: readonly string[];
  readonly optional?: boolean;
}

export interface OpenClawLogger {
  readonly debug?: (message: string) => void;
  readonly info?: (message: string) => void;
  readonly warn?: (message: string) => void;
  readonly error?: (message: string) => void;
}

export interface OpenClawPluginApi {
  readonly config?: OpenClawRuntimeConfig;
  readonly pluginConfig?: SuperalignedPluginConfig;
  readonly logger?: OpenClawLogger;
  on<K extends keyof OpenClawHookEventMap>(event: K, handler: OpenClawHookEventMap[K]): void;
  registerTool?(tool: OpenClawToolDefinition | OpenClawPluginToolFactory, opts?: OpenClawPluginToolOptions): void;
  registerMemoryCapability?(capability: OpenClawMemoryCapability): void;
  registerMemoryPromptSupplement?(builder: OpenClawMemoryPromptBuilder): void;
  registerMemoryCorpusSupplement?(adapter: OpenClawMemoryCorpusSupplement): void;
}

export interface OpenClawPluginEntry {
  readonly id: "superaligned";
  readonly name: "Superaligned Memory";
  readonly kind: "memory";
  register(api: OpenClawPluginApi): void;
}
