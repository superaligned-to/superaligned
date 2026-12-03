import { createSuperalignedPlugin } from "./plugin.ts";

export {
  DEFAULT_ACLP_URL,
  DEFAULT_ALLOW_DM_IN_GROUPS,
  DEFAULT_GRAPH,
  DEFAULT_MODE,
  DEFAULT_RECALL_LIMIT,
  DEFAULT_TIMEOUT_MS,
  DEFAULT_URL,
  resolveConfig,
} from "./config.ts";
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
  OpenClawAgentEndEvent,
  OpenClawCompactionEvent,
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
  OpenClawScopeFields,
  OpenClawSessionEndEvent,
  OpenClawToolDefinition,
  ResolvedSuperalignedConfig,
  SuperalignedPluginConfig,
} from "./types.ts";

const plugin = createSuperalignedPlugin();

export const register = plugin.register;
export default plugin;
