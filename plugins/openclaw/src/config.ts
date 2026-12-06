import type {
  OpenClawFlushMode,
  OpenClawMemoryMode,
  ResolvedSuperalignedConfig,
  SuperalignedPluginConfig,
} from "./types.ts";

export const DEFAULT_URL = "http://127.0.0.1:8787";
export const DEFAULT_ACLP_URL = "http://127.0.0.1:8788/aclp";
export const DEFAULT_GRAPH = "default";
export const DEFAULT_MODE: OpenClawMemoryMode = "exclusive";
export const DEFAULT_FLUSH: OpenClawFlushMode = "file";
export const DEFAULT_ALLOW_DM_IN_GROUPS = false;
export const DEFAULT_RECALL_LIMIT = 8;
export const DEFAULT_RECALL_ABSTAIN = true;
export const DEFAULT_TIMEOUT_MS = 5000;

const MIN_RECALL_LIMIT = 1;
const MAX_RECALL_LIMIT = 50;
const MIN_TIMEOUT_MS = 100;
const MAX_TIMEOUT_MS = 60000;

const nonEmpty = (value: string | undefined): string | undefined => {
  if (typeof value !== "string") {
    return undefined;
  }
  const trimmed = value.trim();
  return trimmed.length > 0 ? trimmed : undefined;
};

const parseHttpUrl = (value: string, label: string): string => {
  const parsed = URL.parse(value);
  if (parsed === null || (parsed.protocol !== "http:" && parsed.protocol !== "https:")) {
    throw new Error(`${label} must be an http or https URL`);
  }
  return value.replace(/\/+$/, "");
};

const parseMode = (raw: string | undefined): OpenClawMemoryMode => {
  if (raw === undefined) {
    return DEFAULT_MODE;
  }
  if (raw === "exclusive" || raw === "companion") {
    return raw;
  }
  throw new Error(`mode must be "exclusive" or "companion", received "${raw}"`);
};

const parseFlush = (raw: string | undefined): OpenClawFlushMode => {
  if (raw === undefined) {
    return DEFAULT_FLUSH;
  }
  if (raw === "file" || raw === "off") {
    return raw;
  }
  throw new Error(`flush must be "file" or "off", received "${raw}"`);
};

const parseBool = (
  explicit: boolean | undefined,
  envRaw: string | undefined,
  fallback: boolean,
  label: string,
): boolean => {
  if (explicit !== undefined) {
    if (typeof explicit !== "boolean") {
      throw new Error(`${label} must be a boolean`);
    }
    return explicit;
  }
  const trimmed = nonEmpty(envRaw)?.toLowerCase();
  if (trimmed === undefined) {
    return fallback;
  }
  if (trimmed === "true" || trimmed === "1") {
    return true;
  }
  if (trimmed === "false" || trimmed === "0") {
    return false;
  }
  throw new Error(`${label} must be a boolean, received "${trimmed}"`);
};

const parseBoundedInt = (
  explicit: number | undefined,
  envRaw: string | undefined,
  fallback: number,
  min: number,
  max: number,
  label: string,
): number => {
  let value: number;
  if (explicit !== undefined) {
    value = explicit;
  } else {
    const trimmed = nonEmpty(envRaw);
    if (trimmed === undefined) {
      return fallback;
    }
    if (!/^\d+$/.test(trimmed)) {
      throw new Error(`${label} must be an integer between ${min} and ${max}`);
    }
    value = Number.parseInt(trimmed, 10);
  }
  if (!Number.isInteger(value) || value < min || value > max) {
    throw new Error(`${label} must be an integer between ${min} and ${max}`);
  }
  return value;
};

const parseOptionalNonNegative = (
  explicit: number | undefined,
  envRaw: string | undefined,
  label: string,
): number | undefined => {
  let value: number;
  if (explicit !== undefined) {
    value = explicit;
  } else {
    const trimmed = nonEmpty(envRaw);
    if (trimmed === undefined) {
      return undefined;
    }
    value = Number(trimmed);
  }
  if (typeof value !== "number" || !Number.isFinite(value) || value < 0) {
    throw new Error(`${label} must be a finite number greater than or equal to 0`);
  }
  return value;
};

export const resolveConfig = (
  raw?: SuperalignedPluginConfig,
  env: Readonly<Record<string, string | undefined>> = process.env,
): ResolvedSuperalignedConfig => {
  const url = parseHttpUrl(
    nonEmpty(raw?.url) ?? nonEmpty(env.SUPERALIGNED_URL) ?? nonEmpty(env.BFM_URL) ?? DEFAULT_URL,
    "url",
  );
  const aclpUrl = parseHttpUrl(
    nonEmpty(raw?.aclpUrl) ?? nonEmpty(env.SUPERALIGNED_ACLP_URL) ?? nonEmpty(env.BFM_ACLP_URL) ?? DEFAULT_ACLP_URL,
    "aclpUrl",
  );
  const graph = nonEmpty(raw?.graph) ?? nonEmpty(env.SUPERALIGNED_GRAPH) ?? nonEmpty(env.BFM_GRAPH) ?? DEFAULT_GRAPH;
  const token = nonEmpty(raw?.token) ?? nonEmpty(env.SUPERALIGNED_TOKEN) ?? nonEmpty(env.BFM_TOKEN);
  const aclpToken =
    nonEmpty(raw?.aclpToken) ??
    nonEmpty(env.SUPERALIGNED_ACLP_TOKEN) ??
    nonEmpty(env.SUPERALIGNED_WORKER_TOKEN) ??
    nonEmpty(env.BFM_ACLP_TOKEN);
  const allowDmInGroups = parseBool(
    raw?.allowDmInGroups,
    env.SUPERALIGNED_ALLOW_DM_IN_GROUPS,
    DEFAULT_ALLOW_DM_IN_GROUPS,
    "allowDmInGroups",
  );
  const mode = parseMode(nonEmpty(raw?.mode) ?? nonEmpty(env.SUPERALIGNED_OPENCLAW_MODE));
  const flush = parseFlush(nonEmpty(raw?.flush) ?? nonEmpty(env.SUPERALIGNED_OPENCLAW_FLUSH));
  const recallLimit = parseBoundedInt(
    raw?.recallLimit,
    env.SUPERALIGNED_RECALL_LIMIT,
    DEFAULT_RECALL_LIMIT,
    MIN_RECALL_LIMIT,
    MAX_RECALL_LIMIT,
    "recallLimit",
  );
  const recallAbstain = parseBool(
    raw?.recallAbstain,
    env.SUPERALIGNED_RECALL_ABSTAIN,
    DEFAULT_RECALL_ABSTAIN,
    "recallAbstain",
  );
  const recallAbstainFloor = parseOptionalNonNegative(
    raw?.recallAbstainFloor,
    env.SUPERALIGNED_RECALL_ABSTAIN_FLOOR,
    "recallAbstainFloor",
  );
  const timeoutMs = parseBoundedInt(
    raw?.timeoutMs,
    env.SUPERALIGNED_TIMEOUT_MS,
    DEFAULT_TIMEOUT_MS,
    MIN_TIMEOUT_MS,
    MAX_TIMEOUT_MS,
    "timeoutMs",
  );

  return {
    url,
    aclpUrl,
    graph,
    ...(token === undefined ? {} : { token }),
    ...(aclpToken === undefined ? {} : { aclpToken }),
    allowDmInGroups,
    mode,
    flush,
    recallLimit,
    recallAbstain,
    ...(recallAbstainFloor === undefined ? {} : { recallAbstainFloor }),
    timeoutMs,
  };
};
