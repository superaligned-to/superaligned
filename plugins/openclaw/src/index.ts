import { createSuperalignedPlugin } from "./plugin.ts";

export {
  DEFAULT_ACLP_URL,
  DEFAULT_ALLOW_DM_IN_GROUPS,
  DEFAULT_FLUSH,
  DEFAULT_GRAPH,
  DEFAULT_MODE,
  DEFAULT_RECALL_ABSTAIN,
  DEFAULT_RECALL_LIMIT,
  DEFAULT_TIMEOUT_MS,
  DEFAULT_URL,
  resolveConfig,
} from "./config.ts";
export {
  buildFlushPlan,
  DEFAULT_FLUSH_PROMPT,
  DEFAULT_FLUSH_SYSTEM_PROMPT,
  DEFAULT_FORCE_FLUSH_TRANSCRIPT_BYTES,
  DEFAULT_RESERVE_TOKENS_FLOOR,
  DEFAULT_SOFT_THRESHOLD_TOKENS,
} from "./flush-plan.ts";
export {
  type CreateSuperalignedPluginOptions,
  createSuperalignedPlugin,
  PLUGIN_ID,
  PLUGIN_KIND,
  PLUGIN_NAME,
  PLUGIN_VERSION,
} from "./plugin.ts";
export type {
  OpenClawAfterToolCallEvent,
  OpenClawAgentDefaults,
  OpenClawAgentEndEvent,
  OpenClawCompactionEvent,
  OpenClawCompactionSettings,
  OpenClawFlushMode,
  OpenClawHookContext,
  OpenClawHookEventMap,
  OpenClawLlmOutputEvent,
  OpenClawLlmUsage,
  OpenClawLogger,
  OpenClawMemoryArtifact,
  OpenClawMemoryCapability,
  OpenClawMemoryCorpusHit,
  OpenClawMemoryCorpusSupplement,
  OpenClawMemoryFlushPlan,
  OpenClawMemoryFlushPlanInput,
  OpenClawMemoryFlushPlanResolver,
  OpenClawMemoryFlushSettings,
  OpenClawMemoryItem,
  OpenClawMemoryMode,
  OpenClawMemoryPromptBuilder,
  OpenClawMemoryPromptBuilderInput,
  OpenClawMemoryPublicArtifacts,
  OpenClawMemoryRuntime,
  OpenClawMessage,
  OpenClawPluginApi,
  OpenClawPluginEntry,
  OpenClawPromptBuildEvent,
  OpenClawPromptBuildResult,
  OpenClawRuntimeConfig,
  OpenClawScopeFields,
  OpenClawSessionEndEvent,
  OpenClawToolDefinition,
  ResolvedSuperalignedConfig,
  SuperalignedPluginConfig,
} from "./types.ts";

const plugin = createSuperalignedPlugin();

export const register = plugin.register;
export default plugin;
