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
  readonly recallAbstain?: boolean;
  readonly recallAbstainFloor?: number;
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
  readonly recallAbstain: boolean;
  readonly recallAbstainFloor?: number;
  readonly timeoutMs: number;
}

export interface OpenClawScopeFields {
  readonly sessionId?: string;
  readonly sessionKey?: string;
  readonly agentId?: string;
  readonly channel?: string;
  readonly channelId?: string;
  readonly messageProvider?: string;
  readonly chatType?: string;
  readonly isGroup?: boolean;
  readonly peer?: string | { readonly id?: string };
  readonly peerId?: string;
  readonly groupId?: string;
  readonly conversationId?: string;
  readonly workspace?: string;
  readonly workspaceDir?: string;
  readonly repo?: string;
  readonly cwd?: string;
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

export interface OpenClawMemoryPromptBuilderInput {
  readonly query?: string;
  readonly prompt?: string;
  readonly sessionId?: string;
  readonly workspace?: string;
}

export type OpenClawMemoryPromptBuilder = (
  input?: OpenClawMemoryPromptBuilderInput,
) => Promise<string | undefined> | string | undefined;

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

export interface OpenClawRuntimeConfig {
  readonly agents?: {
    readonly defaults?: OpenClawAgentDefaults;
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

export interface OpenClawMemoryRuntime {
  readonly recall: (
    query: string,
    opts?: {
      readonly sessionId?: string;
      readonly limit?: number;
      readonly graph?: string;
      readonly workspace?: string;
    },
  ) => Promise<readonly OpenClawMemoryItem[]>;
  readonly search: (
    text: string,
    opts?: {
      readonly limit?: number;
      readonly graph?: string;
    },
  ) => Promise<unknown>;
  readonly flush: (sessionId: string, reason?: string) => Promise<void>;
  readonly health: () => Promise<boolean>;
}

export interface OpenClawMemoryArtifact {
  readonly name: string;
  readonly kind: string;
  readonly uri: string;
}

export interface OpenClawMemoryPublicArtifacts {
  readonly provider: string;
  readonly graph: string;
  readonly url: string;
  readonly aclpUrl: string;
  readonly mode: OpenClawMemoryMode;
  readonly listArtifacts: () => Promise<readonly OpenClawMemoryArtifact[]>;
}

export interface OpenClawMemoryCapability {
  readonly id: string;
  readonly promptBuilder: OpenClawMemoryPromptBuilder;
  readonly flushPlanResolver: OpenClawMemoryFlushPlanResolver;
  readonly runtime: OpenClawMemoryRuntime;
  readonly publicArtifacts: OpenClawMemoryPublicArtifacts;
}

export interface OpenClawMemoryCorpusHit {
  readonly id?: string;
  readonly content: string;
  readonly source: string;
}

export interface OpenClawMemoryCorpusSupplement {
  readonly id: string;
  readonly search: (
    query: string,
    opts?: {
      readonly limit?: number;
      readonly sessionId?: string;
      readonly workspace?: string;
    },
  ) => Promise<readonly OpenClawMemoryCorpusHit[]>;
  readonly write: (
    content: string,
    opts?: {
      readonly category?: string;
      readonly sessionId?: string;
      readonly workspace?: string;
      readonly entityRef?: string;
    },
  ) => Promise<unknown>;
}

export interface OpenClawToolDefinition {
  readonly name: string;
  readonly description: string;
  readonly promptGuidance: string;
  readonly inputSchema: Readonly<Record<string, unknown>>;
  readonly execute: (args: Readonly<Record<string, unknown>>, ctx?: OpenClawHookContext) => Promise<unknown>;
}

export interface OpenClawLogger {
  readonly debug?: (message: string) => void;
  readonly info?: (message: string) => void;
  readonly warn?: (message: string) => void;
  readonly error?: (message: string) => void;
}

export interface OpenClawPluginApi {
  readonly config?: SuperalignedPluginConfig;
  readonly pluginConfig?: SuperalignedPluginConfig;
  readonly logger?: OpenClawLogger;
  on<K extends keyof OpenClawHookEventMap>(event: K, handler: OpenClawHookEventMap[K]): void;
  registerTool?(tool: OpenClawToolDefinition): void;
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
