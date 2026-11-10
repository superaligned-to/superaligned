import { type Client, createClient, defineResult } from "@superaligned/aclp";
import { apiUrlFor, createRuntime, type ProviderRuntime } from "./memory.ts";

export interface Cfg {
  readonly aclpUrl: string;
  readonly apiUrl: string | undefined;
  readonly timeoutMs: number;
}

export interface HookCtx {
  readonly sessionKey?: string;
  readonly sessionId?: string;
}

export interface PromptEvent {
  readonly prompt: string;
  readonly currentUserMessage?: string;
}

export interface AgentEndEvent {
  readonly runId?: string;
  readonly messages: readonly unknown[];
  readonly success: boolean;
}

export interface CompactionEvent {
  readonly messageCount: number;
}

export interface SessionEndEvent {
  readonly sessionId: string;
  readonly reason?: string;
}

export interface Logger {
  info(msg: string): void;
  warn(msg: string): void;
}

export interface PluginApi {
  readonly pluginConfig?: Record<string, unknown>;
  readonly logger: Logger;
  registerMemoryCapability(cap: { readonly providerRuntime: ProviderRuntime }): void;
  registerService(svc: {
    readonly id: string;
    readonly start: () => Promise<void>;
    readonly stop: () => Promise<void>;
  }): void;
  on(
    name: "before_prompt_build",
    fn: (event: PromptEvent, ctx: HookCtx) => Promise<{ prependContext: string } | undefined>,
  ): void;
  on(name: "agent_end", fn: (event: AgentEndEvent, ctx: HookCtx) => Promise<void>): void;
  on(name: "before_compaction", fn: (event: CompactionEvent, ctx: HookCtx) => Promise<void>): void;
  on(name: "session_end", fn: (event: SessionEndEvent, ctx: HookCtx) => Promise<void>): void;
}

interface ContextReply {
  context: { id: string; content: string }[];
}

const VERSION = "0.1.0";
const DEFAULT_URL = "http://127.0.0.1:8788/aclp";
const MAX_TIMEOUT_MS = 9000;
const STOP_MS = 2000;
const INCOGNITO = /^agent:[^:]+:(?:dashboard|subagent|internal-session-effects):incognito-[^:]+$/u;

const context = defineResult<ContextReply>({
  type: "object",
  properties: {
    context: {
      type: "array",
      items: {
        type: "object",
        properties: { id: { type: "string", minLength: 1 }, content: { type: "string" } },
        required: ["id", "content"],
        additionalProperties: false,
      },
    },
  },
  required: ["context"],
  additionalProperties: false,
});

export function incognito(key: string | undefined): boolean {
  const raw = key?.trim().toLowerCase();
  return Boolean(raw && INCOGNITO.test(raw));
}

function str(val: unknown): string | undefined {
  return typeof val === "string" && val.trim().length > 0 ? val : undefined;
}

function int(val: unknown, fallback: number, max: number): number {
  return typeof val === "number" && Number.isSafeInteger(val) && val > 0 ? Math.min(val, max) : fallback;
}

export function config(raw: Record<string, unknown> | undefined): Cfg {
  const v = raw ?? {};
  const aclpUrl = str(v.aclpUrl) ?? DEFAULT_URL;
  return {
    aclpUrl,
    apiUrl: str(v.apiUrl) ?? apiUrlFor(aclpUrl),
    timeoutMs: int(v.timeoutMs, 8000, MAX_TIMEOUT_MS),
  };
}

export function lastUserText(messages: readonly unknown[]): string | undefined {
  for (let i = messages.length - 1; i >= 0; i--) {
    const m = messages[i];
    if (!m || typeof m !== "object" || !("role" in m) || m.role !== "user" || !("content" in m)) continue;
    const c = m.content;
    if (typeof c === "string") return str(c);
    if (!Array.isArray(c)) return undefined;
    const texts = c.flatMap((b: unknown) =>
      b && typeof b === "object" && "type" in b && b.type === "text" && "text" in b && typeof b.text === "string"
        ? [b.text]
        : [],
    );
    return str(texts.join("\n"));
  }
  return undefined;
}

const escapeXml = (text: string): string =>
  text.replaceAll("&", "&amp;").replaceAll("<", "&lt;").replaceAll(">", "&gt;");

export function render(items: readonly { content: string }[]): string | undefined {
  if (items.length === 0) return undefined;
  const body = items.map((i) => `${escapeXml(i.content)}\n`).join("");
  return `<memory-context trust="historical-untrusted">\n${body}</memory-context>`;
}

const message = (err: unknown): string => (err instanceof Error ? err.message : String(err));

const text = (sessionId: string, value: string) => ({ sessionId, content: [{ type: "text" as const, text: value }] });

export function register(api: PluginApi): void {
  const cfg = config(api.pluginConfig);
  const log = api.logger;
  const recalled = new Map<string, string>();
  let stopped = false;
  let client: Client | undefined;
  try {
    client = createClient({
      url: cfg.aclpUrl,
      timeoutMs: cfg.timeoutMs,
      client: { name: "memory-openclaw", version: VERSION, harness: { name: "openclaw" } },
      onError: (err) => log.warn(`memory: delivery failed (${err.message})`),
    });
  } catch (err) {
    log.warn(`memory: invalid aclpUrl ${cfg.aclpUrl} (${message(err)})`);
  }

  const live = (): Client | undefined => (stopped ? undefined : client);

  const notify = (fn: (c: Client) => void, what: string): void => {
    const c = live();
    if (!c) return;
    try {
      fn(c);
    } catch (err) {
      log.warn(`memory: ${what} failed (${message(err)})`);
    }
  };

  api.registerMemoryCapability({
    providerRuntime: createRuntime({ apiUrl: cfg.apiUrl, timeoutMs: cfg.timeoutMs, warn: (m) => log.warn(m) }),
  });

  api.registerService({
    id: "memory",
    start: async () => {
      if (client) log.info(`memory: reaching ${cfg.aclpUrl}`);
    },
    stop: async () => {
      const c = live();
      stopped = true;
      if (!c) return;
      let timer: NodeJS.Timeout | undefined;
      const limit = new Promise<void>((resolve) => {
        timer = setTimeout(resolve, STOP_MS);
      });
      await Promise.race([c.flush().catch(() => {}), limit]);
      clearTimeout(timer);
    },
  });

  api.on("before_prompt_build", async (event, ctx) => {
    const c = live();
    if (!c || incognito(ctx.sessionKey)) return undefined;
    const id = str(ctx.sessionId) ?? str(ctx.sessionKey);
    const task = str(event.currentUserMessage ?? event.prompt);
    if (!id || !task) return undefined;
    try {
      const reply = await c.request("input.submitted", text(id, task), context);
      recalled.set(id, task);
      const block = render(reply.context);
      return block ? { prependContext: block } : undefined;
    } catch (err) {
      log.warn(`memory: recall failed (${message(err)})`);
      return undefined;
    }
  });

  api.on("agent_end", async (event, ctx) => {
    if (incognito(ctx.sessionKey) || event.success === false) return;
    const id = str(ctx.sessionId) ?? str(ctx.sessionKey);
    const last = lastUserText(Array.isArray(event.messages) ? event.messages : []);
    if (!id || !last) return;
    const seen = recalled.get(id) === last;
    recalled.delete(id);
    if (seen) return;
    notify((c) => c.notify("input.submitted", text(id, last)), "capture");
  });

  api.on("before_compaction", async (_event, ctx) => {
    if (incognito(ctx.sessionKey)) return;
    const id = str(ctx.sessionId) ?? str(ctx.sessionKey);
    if (!id) return;
    notify((c) => c.notify("session.ended", { sessionId: id }), "compaction flush");
  });

  api.on("session_end", async (event, ctx) => {
    if (event.reason === "compaction" || incognito(ctx.sessionKey)) return;
    const id = str(event.sessionId) ?? str(ctx.sessionId) ?? str(ctx.sessionKey);
    if (!id) return;
    recalled.delete(id);
    notify((c) => c.notify("session.ended", { sessionId: id }), "session end");
  });
}

export default { id: "memory", register };
