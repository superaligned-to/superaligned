import type { OpenClawMemoryFlushPlan, OpenClawMemoryFlushPlanInput } from "./types.ts";

export const DEFAULT_SOFT_THRESHOLD_TOKENS = 4000;
export const DEFAULT_FORCE_FLUSH_TRANSCRIPT_BYTES = 2097152;
export const DEFAULT_RESERVE_TOKENS_FLOOR = 20000;

export const DEFAULT_FLUSH_PROMPT =
  "Pre-compaction memory flush. Store durable memories only in memory/YYYY-MM-DD.md (create memory/ if needed). " +
  "Treat workspace bootstrap/reference files such as MEMORY.md, DREAMS.md, SOUL.md, TOOLS.md, and AGENTS.md as " +
  "read-only during this flush; never overwrite, replace, or edit them. If memory/YYYY-MM-DD.md already exists, " +
  "APPEND new content only and do not overwrite existing entries. Do NOT create timestamped variant files " +
  "(e.g., YYYY-MM-DD-HHMM.md); always use the canonical YYYY-MM-DD.md filename. If nothing to store, reply with NO_REPLY.";

export const DEFAULT_FLUSH_SYSTEM_PROMPT =
  "Pre-compaction memory flush turn. The session is near auto-compaction; capture durable memories to disk. " +
  "Store durable memories only in memory/YYYY-MM-DD.md (create memory/ if needed). Treat workspace " +
  "bootstrap/reference files such as MEMORY.md, DREAMS.md, SOUL.md, TOOLS.md, and AGENTS.md as read-only during " +
  "this flush; never overwrite, replace, or edit them. If memory/YYYY-MM-DD.md already exists, APPEND new content " +
  "only and do not overwrite existing entries. You may reply, but usually NO_REPLY is correct.";

const NO_REPLY_SUFFIX = "\n\nIf no user-visible reply is needed, start with NO_REPLY.";
const DATE_PLACEHOLDER = "YYYY-MM-DD";

const nonNegInt = (value: unknown): number | undefined =>
  typeof value === "number" && Number.isFinite(value) && value >= 0 ? Math.floor(value) : undefined;

const resolveTimeZone = (raw: unknown): string => {
  const fallback = Intl.DateTimeFormat().resolvedOptions().timeZone;
  if (typeof raw !== "string" || raw.trim().length === 0) {
    return fallback;
  }
  const candidate = raw.trim();
  try {
    new Intl.DateTimeFormat("en-US", { timeZone: candidate });
    return candidate;
  } catch (error) {
    if (error instanceof RangeError) {
      return fallback;
    }
    throw error;
  }
};

const formatDateStamp = (nowMs: number, timeZone: string): string => {
  const parts = new Intl.DateTimeFormat("en-US", {
    timeZone,
    year: "numeric",
    month: "2-digit",
    day: "2-digit",
  }).formatToParts(new Date(nowMs));
  const partOf = (type: Intl.DateTimeFormatPartTypes): string => parts.find((part) => part.type === type)?.value ?? "";
  return `${partOf("year")}-${partOf("month")}-${partOf("day")}`;
};

const resolveText = (raw: string | undefined, fallback: string, dateStamp: string): string => {
  const custom = raw?.trim();
  const base =
    custom === undefined || custom.length === 0
      ? fallback
      : custom.includes("NO_REPLY")
        ? custom
        : `${custom}${NO_REPLY_SUFFIX}`;
  return base.replaceAll(DATE_PLACEHOLDER, dateStamp);
};

export const buildFlushPlan = (input: OpenClawMemoryFlushPlanInput): OpenClawMemoryFlushPlan | null => {
  const defaults = input.cfg?.agents?.defaults;
  const compaction = defaults?.compaction;
  const memoryFlush = compaction?.memoryFlush;
  if (memoryFlush?.enabled === false) {
    return null;
  }

  const dateStamp = formatDateStamp(input.nowMs ?? Date.now(), resolveTimeZone(defaults?.userTimezone));
  const model = memoryFlush?.model?.trim() || undefined;

  return {
    softThresholdTokens: nonNegInt(memoryFlush?.softThresholdTokens) ?? DEFAULT_SOFT_THRESHOLD_TOKENS,
    forceFlushTranscriptBytes:
      nonNegInt(memoryFlush?.forceFlushTranscriptBytes) ?? DEFAULT_FORCE_FLUSH_TRANSCRIPT_BYTES,
    reserveTokensFloor: nonNegInt(compaction?.reserveTokensFloor) ?? DEFAULT_RESERVE_TOKENS_FLOOR,
    ...(model === undefined ? {} : { model }),
    prompt: resolveText(memoryFlush?.prompt, DEFAULT_FLUSH_PROMPT, dateStamp),
    systemPrompt: resolveText(memoryFlush?.systemPrompt, DEFAULT_FLUSH_SYSTEM_PROMPT, dateStamp),
    relativePath: `memory/${dateStamp}.md`,
  };
};
