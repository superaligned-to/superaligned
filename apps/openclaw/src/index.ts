import { createHash } from "node:crypto";
import { homedir } from "node:os";
import {
  connectClient,
  connectProcess,
  createContextHost,
  grantsMapping,
  manifestMapping,
  type ContextClient,
  type ContextHost,
  type HostEvent,
  type HostSession,
  type ModelAdapter,
  type Scope,
} from "../vendor/aclp-sdk.mjs";

export interface Cfg {
  readonly bin: string;
  readonly namespace: string;
  readonly maxItems: number;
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
  registerMemoryCapability(cap: Record<string, never>): void;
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
  on(name: "session_end", fn: (event: SessionEndEvent, ctx: HookCtx) => Promise<void>): void;
}

const VERSION = "0.1.0";
const BOUNDARY = "model.before_request";
const RENDERER = "memory-openclaw-1";
const TOKENIZER = { id: "memory-openclaw-estimate", revision: "1" };
const EVENTS = ["message.received", "session.ended"];
const FIELDS = ["current_task", "message_text"];
const MAX_TOKENS = 2000;
const MAX_BYTES = 8192;
const MAX_TIMEOUT_MS = 9000;
const REBUILD_AT = 9000;
const RETRY_MS = 5000;
const INCOGNITO = /^agent:[^:]+:(?:dashboard|subagent|internal-session-effects):incognito-[^:]+$/u;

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
  return {
    bin: str(v.bin) ?? "memory",
    namespace: str(v.namespace) ?? "default",
    maxItems: int(v.maxItems, 8, 50),
    timeoutMs: int(v.timeoutMs, 8000, MAX_TIMEOUT_MS),
  };
}

export function hash(...parts: readonly string[]): string {
  return createHash("sha256").update(parts.join("\u0000")).digest("hex");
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

function estimate(text: string): number {
  return Math.ceil(text.length / 4);
}

function createAdapter(texts: Map<string, string>): ModelAdapter {
  return {
    exactAccounting: false,
    residency: "append_only",
    rendererRevision: RENDERER,
    render(requestId, target, baseline, blocks) {
      const rendered = blocks.map((b) => ({
        installationId: b.installationId,
        items: structuredClone(b.items),
        text: b.items.map((i) => i.content).join("\n\n"),
      }));
      const context = rendered
        .map((b) => b.text)
        .filter(Boolean)
        .join("\n\n");
      return {
        requestId,
        target: structuredClone(target),
        rendererRevision: RENDERER,
        baseline: [...baseline],
        blocks: rendered,
        context,
        payload: [...baseline, context].join("\n\n"),
      };
    },
    async count(input) {
      return {
        snapshot: input,
        tokenizer: input.target.tokenizer,
        rendererRevision: input.rendererRevision,
        fullInputTokens: estimate(input.payload),
        contextContainerTokens: estimate(input.context),
        providerBlockTokens: Object.fromEntries(input.blocks.map((b) => [b.installationId, estimate(b.text)])),
      };
    },
    handoff(input) {
      texts.set(input.requestId, input.context);
      return { disposition: Promise.resolve({ kind: "unknown", reason: "openclaw_prompt_hook" }) };
    },
  };
}

export interface Link {
  ready(): Promise<boolean>;
  granted(type: HostEvent["type"]): boolean;
  session(id: string): Promise<HostSession | undefined>;
  take(requestId: string): string;
  end(id: string): Promise<void>;
  close(drainTimeoutMs: number): Promise<void>;
}

export function createLink(cfg: Cfg, log: Logger): Link {
  const scope: Scope = { kind: "project", id: cfg.namespace };
  const wire = {
    manifest_version: "0.1",
    server: { id: "memory", name: "Memory" },
    transport: { type: "stdio", command: cfg.bin, args: ["aclp", "serve"] },
    requires: { boundaries: [BOUNDARY], profiles: [] },
    requests: {
      profiles: ["events-v1", "changes-v1"],
      events: EVENTS,
      input_fields: FIELDS,
      scopes: [scope],
    },
  };
  const manifest = manifestMapping.fromWire(wire);
  const grants = grantsMapping.fromWire({ events: EVENTS, input_fields: FIELDS, scopes: [scope] });
  const installationId = `openclaw:memory:${hash(cfg.namespace).slice(0, 16)}`;
  const texts = new Map<string, string>();
  const adapter = createAdapter(texts);
  let host: ContextHost | undefined;
  let client: ContextClient | undefined;
  let sessions = new Map<string, HostSession>();
  let opened = 0;
  let building: Promise<boolean> | undefined;
  let retryAt = 0;
  let closed = false;

  const env = (): Record<string, string> =>
    Object.fromEntries(
      (["PATH", "HOME"] as const).flatMap((k) => (process.env[k] === undefined ? [] : [[k, process.env[k]]])),
    );

  async function connect(): Promise<ContextClient> {
    const transport = await connectProcess({
      command: cfg.bin,
      args: ["aclp", "serve"],
      cwd: homedir(),
      env: env(),
      killTimeoutMs: 2000,
      maxStderrBytes: 4096,
      stderr: (chunk) => {
        const text = Buffer.from(chunk).toString("utf8").trimEnd();
        if (text) log.warn(`memory: ${text}`);
      },
    });
    try {
      return await connectClient(
        manifest,
        transport,
        {
          versions: ["0.1"],
          installationId,
          host: { name: "memory-openclaw", version: VERSION },
          capabilities: { boundaries: [BOUNDARY], profiles: ["events-v1", "changes-v1"], residency: "append_only" },
          grants,
          limits: { maxFrameBytes: 1048576, maxInflightResolves: 4 },
        },
        { initializeTimeoutMs: 5000 },
      );
    } catch (err) {
      await transport.close();
      throw err;
    }
  }

  async function build(): Promise<boolean> {
    const old = host;
    host = undefined;
    client = undefined;
    sessions = new Map();
    opened = 0;
    await old?.close({ drainTimeoutMs: 1000 });
    try {
      const c = await connect();
      if (closed) {
        await c.close();
        return false;
      }
      client = c;
      host = createContextHost({
        providers: [
          {
            installationId,
            client: c,
            order: 1,
            maxTokens: MAX_TOKENS,
            maxItems: cfg.maxItems,
            maxBytes: MAX_BYTES,
            timeoutMs: cfg.timeoutMs,
            required: false,
          },
        ],
        adapter,
        limits: { maxSessions: REBUILD_AT + 1000 },
      });
      return true;
    } catch (err) {
      retryAt = Date.now() + RETRY_MS;
      log.warn(`memory: bridge unavailable (${err instanceof Error ? err.message : String(err)})`);
      return false;
    }
  }

  function rebuild(): Promise<boolean> {
    building ??= build().finally(() => {
      building = undefined;
    });
    return building;
  }

  async function ready(): Promise<boolean> {
    if (closed) return false;
    if (building) return building;
    if (host && client?.state === "ready") return true;
    if (Date.now() < retryAt) return false;
    return rebuild();
  }

  return {
    ready,

    granted(type) {
      const n = client?.state === "ready" ? client.negotiated : undefined;
      return Boolean(n?.profiles.includes("events-v1") && n.grants.events.includes(type));
    },

    async session(id) {
      if (!(await ready())) return undefined;
      const known = sessions.get(id);
      if (known) return known;
      if (opened >= REBUILD_AT && !(await rebuild())) return undefined;
      if (!host) return undefined;
      try {
        const s = host.openSession({ sessionId: id, scope });
        opened++;
        sessions.set(id, s);
        return s;
      } catch {
        return undefined;
      }
    },

    take(requestId) {
      const text = texts.get(requestId) ?? "";
      texts.delete(requestId);
      return text;
    },

    async end(id) {
      const s = sessions.get(id);
      sessions.delete(id);
      await s?.end();
    },

    async close(drainTimeoutMs) {
      closed = true;
      await building;
      const h = host;
      const c = client;
      host = undefined;
      client = undefined;
      await (h ?? c)?.close({ drainTimeoutMs });
    },
  };
}

interface State {
  sequence: number;
  readonly causes: string[];
}

export function register(api: PluginApi): void {
  const cfg = config(api.pluginConfig);
  const log = api.logger;
  const link = createLink(cfg, log);
  const states = new Map<string, State>();

  const state = (id: string): State => {
    const known = states.get(id);
    if (known) return known;
    const s: State = { sequence: 0, causes: [] };
    states.set(id, s);
    return s;
  };

  async function emit(id: string, event: HostEvent): Promise<void> {
    const hs = await link.session(id);
    if (!hs || !link.granted(event.type)) return;
    const s = state(id);
    s.sequence = Math.max(s.sequence + 1, Date.now() * 1000);
    hs.notify({ ...event, sequence: s.sequence });
    s.causes.push(event.eventId);
  }

  api.registerMemoryCapability({});

  api.registerService({
    id: "memory",
    start: async () => {
      if (await link.ready()) log.info(`memory: bridge ready (${cfg.bin} aclp serve)`);
    },
    stop: () => link.close(2000),
  });

  api.on("before_prompt_build", async (event, ctx) => {
    if (incognito(ctx.sessionKey)) return undefined;
    const id = str(ctx.sessionId) ?? str(ctx.sessionKey);
    const task = str(event.currentUserMessage ?? event.prompt);
    if (!id || !task) return undefined;
    try {
      const hs = await link.session(id);
      if (!hs) return undefined;
      const causes = state(id).causes.splice(0);
      const res = await hs.dispatch(
        {
          target: { id, tokenizer: TOKENIZER },
          baseline: [],
          currentInput: { currentTask: task },
          causeEventIds: causes,
          inputLimit: 1000000,
          contextLimit: MAX_TOKENS,
          reservedOutputTokens: 0,
        },
        { deadlineMs: cfg.timeoutMs },
      );
      const text = link.take(res.modelRequestId).trim();
      return text ? { prependContext: `<memory-context>\n${text}\n</memory-context>` } : undefined;
    } catch (err) {
      log.warn(`memory: recall failed (${err instanceof Error ? err.message : String(err)})`);
      return undefined;
    }
  });

  api.on("agent_end", async (event, ctx) => {
    if (incognito(ctx.sessionKey) || event.success === false) return;
    const id = str(ctx.sessionId) ?? str(ctx.sessionKey);
    const text = lastUserText(Array.isArray(event.messages) ? event.messages : []);
    if (!id || !text) return;
    try {
      await emit(id, {
        sessionId: id,
        sequence: 0,
        eventId: hash("message.received", id, event.runId ?? text),
        type: "message.received",
        data: { messageText: text },
        truncations: [],
      });
    } catch (err) {
      log.warn(`memory: capture failed (${err instanceof Error ? err.message : String(err)})`);
    }
  });

  api.on("session_end", async (event, ctx) => {
    if (event.reason === "compaction" || incognito(ctx.sessionKey)) return;
    const id = str(event.sessionId) ?? str(ctx.sessionId) ?? str(ctx.sessionKey);
    if (!id) return;
    try {
      await emit(id, {
        sessionId: id,
        sequence: 0,
        eventId: hash("session.ended", id),
        type: "session.ended",
        data: {},
        truncations: [],
      });
      await link.end(id);
    } catch (err) {
      log.warn(`memory: session end failed (${err instanceof Error ? err.message : String(err)})`);
    } finally {
      states.delete(id);
    }
  });
}

export default { id: "memory", register };
