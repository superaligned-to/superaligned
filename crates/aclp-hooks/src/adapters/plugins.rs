use crate::edits::MANAGED;
use crate::run::VERSION;
use crate::types::{HarnessId, HookRuntime};

fn js_header(harness: HarnessId) -> String {
    let prefix = concat!("/", "/");
    let h = harness.as_str();
    format!("{prefix} {MANAGED}; reinstall with `superaligned connect {h}`.")
}

fn json_str(value: &str) -> String {
    serde_json::to_string(value).unwrap_or_else(|_| "\"\"".to_owned())
}

fn json_argv(argv: &[String]) -> String {
    serde_json::to_string(argv).unwrap_or_else(|_| "[]".to_owned())
}

fn js_invoke_helper(runtime: &HookRuntime, harness: HarnessId) -> String {
    let argv = json_argv(&runtime.hook_argv);
    let h = json_str(harness.as_str());
    format!(
        "import {{ execFile }} from \"node:child_process\";\n\nconst HOOK_ARGV = {argv};\nconst HARNESS = {h};\n\nfunction invokeHook(event, payload, timeoutMs = 15000) {{\n  return new Promise((resolve) => {{\n    const [cmd, ...baseArgs] = HOOK_ARGV;\n    if (!cmd) {{\n      resolve({{}});\n      return;\n    }}\n    const child = execFile(\n      cmd,\n      [...baseArgs, HARNESS, event],\n      {{ timeout: timeoutMs, maxBuffer: 4 * 1024 * 1024, windowsHide: true }},\n      (_err, stdout) => {{\n        try {{\n          resolve(JSON.parse((stdout || \"\").trim() || \"{{}}\"));\n        }} catch {{\n          resolve({{}});\n        }}\n      }},\n    );\n    child.stdin?.on(\"error\", () => {{}});\n    child.stdin?.end(JSON.stringify(payload ?? {{}}));\n  }});\n}}\n"
    )
}

const OPENCODE_PLUGIN_BODY: &str = r#"export default {
  id: "aclp",
  async setup(ctx) {
    const started = new Set();
    const context = new Map();
    const answers = new Map();
    const delivered = new Set();
    const cwd = ctx?.location?.directory ?? ctx?.directory ?? process.cwd();
    const start = async (sessionID) => {
      if (started.has(sessionID)) return;
      started.add(sessionID);
      await invokeHook("session.started", { sessionID, cwd });
    };
    await ctx?.session?.hook?.("prompt", async (input) => {
      const sessionID = input?.sessionID;
      if (typeof sessionID !== "string" || sessionID === "") return;
      await start(sessionID);
      const reply = await invokeHook("prompt", { sessionID, text: input?.prompt?.text, cwd });
      if (reply?.blocked) throw new Error(`ACLP blocked this prompt: ${reply.blocked}`);
      if (reply?.context) context.set(sessionID, reply.context);
    });
    await ctx?.session?.hook?.("context", async (input) => {
      const sessionID = input?.sessionID;
      const text = typeof sessionID === "string" ? context.get(sessionID) : undefined;
      if (!text || !Array.isArray(input?.system)) return;
      context.delete(sessionID);
      input.system.push({ type: "text", text });
    });
    const onTool = (event) => async (input, output) => {
      const sessionID = input?.sessionID;
      if (typeof sessionID !== "string" || sessionID === "") return;
      await start(sessionID);
      const text = input?.result?.content?.map((part) => part?.text ?? "").join("\n");
      const reply = await invokeHook(event, {
        sessionID,
        id: input?.id ?? input?.callID,
        tool: input?.tool,
        input: input?.input ?? input?.args,
        status: input?.status ?? output?.status,
        output: output?.output ?? input?.output ?? text,
        cwd,
      });
      if (event === "tool.before" && reply?.blocked) throw new Error(`ACLP blocked this tool: ${reply.blocked}`);
    };
    await ctx?.tool?.hook?.("execute.before", onTool("tool.before"));
    await ctx?.tool?.hook?.("execute.after", onTool("tool.after"));
    const lastAnswer = async (sessionID) => {
      const messages = await ctx.session.context({ sessionID });
      const parts = messages.findLast((message) => message.type === "assistant")?.content ?? [];
      return parts.flatMap((part) => (part.type === "text" ? [part.text] : [])).join("\n");
    };
    await ctx?.session?.hook?.("experimental.idle", async (input) => {
      const sessionID = input?.sessionID;
      if (!started.has(sessionID)) return;
      const response = await lastAnswer(sessionID).catch(() => undefined);
      if (response === undefined) return;
      delivered.add(sessionID);
      await invokeHook("session.idle", { sessionID, response, cwd });
    });
    const onEvent = {
      "session.text.ended": async ({ sessionID, text }) => {
        if (text?.trim()) answers.set(sessionID, text);
      },
      "session.execution.succeeded": async ({ sessionID }) => {
        const response = answers.get(sessionID);
        answers.delete(sessionID);
        if (delivered.delete(sessionID)) return;
        await invokeHook("session.idle", { sessionID, response, cwd });
      },
      "session.execution.failed": async ({ sessionID }) => {
        answers.delete(sessionID);
      },
      "session.execution.interrupted": async ({ sessionID }) => {
        answers.delete(sessionID);
      },
      "session.compaction.started": async ({ sessionID, reason }) => {
        await invokeHook("session.compacting", { sessionID, reason, cwd });
      },
      "session.deleted": async ({ sessionID }) => {
        started.delete(sessionID);
        context.delete(sessionID);
        answers.delete(sessionID);
        delivered.delete(sessionID);
        await invokeHook("session.deleted", { sessionID, cwd });
      },
    };
    const stop = new AbortController();
    const listen = async () => {
      const events = ctx?.event?.subscribe?.({ types: Object.keys(onEvent), signal: stop.signal });
      for await (const event of events ?? []) {
        if (started.has(event?.data?.sessionID)) await onEvent[event.type]?.(event.data);
      }
    };
    const listening = listen().catch(() => {});
    return async () => {
      stop.abort();
      await listening;
      const ids = [...started];
      started.clear();
      await Promise.all(ids.map((sessionID) => invokeHook("session.deleted", { sessionID, cwd })));
    };
  },
};
"#;

#[must_use]
pub fn opencode_plugin_file(runtime: &HookRuntime) -> String {
    let header = js_header(HarnessId::Opencode);
    let helper = js_invoke_helper(runtime, HarnessId::Opencode);
    format!("{header}\n{helper}\n{OPENCODE_PLUGIN_BODY}")
}

#[must_use]
pub fn pi_extension_file(runtime: &HookRuntime, harness: HarnessId) -> String {
    let header = js_header(harness);
    let helper = js_invoke_helper(runtime, harness);
    format!(
        "{header}\n{helper}\nexport default function aclpExtension(pi: any) {{\n  const pending = new Map<string, string>();\n  const sid = (ctx: any) => {{\n    const id = ctx?.sessionManager?.getSessionId?.();\n    return typeof id === \"string\" && id !== \"\" ? id : undefined;\n  }};\n  const cwdOf = (ctx: any) => ctx?.cwd ?? process.cwd();\n  for (const name of [\"session_start\", \"tool_result\", \"session_before_compact\", \"message_end\", \"agent_end\", \"session_shutdown\"]) {{\n    pi?.on?.(name, async (event: any, ctx: any) => {{\n      const id = sid(ctx);\n      if (id) await invokeHook(name, {{ ...(event ?? {{}}), sessionId: id, cwd: cwdOf(ctx) }});\n      return undefined;\n    }});\n  }}\n  pi?.on?.(\"tool_call\", async (event: any, ctx: any) => {{\n    const id = sid(ctx);\n    if (!id) return undefined;\n    const reply: any = await invokeHook(\"tool_call\", {{ ...(event ?? {{}}), sessionId: id, cwd: cwdOf(ctx) }});\n    if (reply?.blocked) {{\n      return {{ block: true, reason: `ACLP blocked this tool: ${{reply.blocked}}` }};\n    }}\n    return undefined;\n  }});\n  pi?.on?.(\"input\", async (event: any, ctx: any) => {{\n    const id = sid(ctx);\n    if (!id) return undefined;\n    const reply: any = await invokeHook(\"input\", {{ ...(event ?? {{}}), sessionId: id, cwd: cwdOf(ctx) }});\n    if (reply?.blocked) {{\n      ctx?.ui?.notify?.(`ACLP blocked this prompt: ${{reply.blocked}}`, \"error\");\n      return {{ handled: true }};\n    }}\n    if (reply?.context) pending.set(id, reply.context);\n    return undefined;\n  }});\n  pi?.on?.(\"before_agent_start\", async (_event: any, ctx: any) => {{\n    const id = sid(ctx);\n    const text = id ? pending.get(id) : undefined;\n    if (!id || !text) return undefined;\n    pending.delete(id);\n    return {{ message: {{ customType: \"aclp-context\", content: text, display: false }} }};\n  }});\n}}\n"
    )
}

const OPENCLAW_PLUGIN_BODY: &str = r#"import { readFile } from "node:fs/promises";
import { homedir } from "node:os";
import { join } from "node:path";

const PLUGIN_ID = "aclp";
const REFRESH_LEEWAY_MS = 300000;
const CLOUD_ORIGINS = new Set(["https://platform.superaligned.to", "https://app.superaligned.to"]);

function sameCloudOrigin(left, right) {
  const a = new URL(left).origin;
  const b = new URL(right).origin;
  return a === b || (CLOUD_ORIGINS.has(a) && CLOUD_ORIGINS.has(b));
}

async function readCloud(url) {
  try {
    const cloud = JSON.parse(await readFile(join(homedir(), ".superaligned", "cloud.json"), "utf8"));
    return sameCloudOrigin(cloud.url, url) ? cloud : undefined;
  } catch {
    return undefined;
  }
}

let refreshing;

function refreshCloud(url) {
  refreshing ??= new Promise((resolve) => {
    execFile(SUPERALIGNED_BIN, ["status", "--url", url], { windowsHide: true }, () => {
      refreshing = undefined;
      resolve();
    });
  });
  return refreshing;
}

async function untilAborted(work, signal) {
  signal.throwIfAborted();
  let abort;
  const aborted = new Promise((_resolve, reject) => {
    abort = () => reject(signal.reason);
    signal.addEventListener("abort", abort);
  });
  try {
    await Promise.race([work, aborted]);
  } finally {
    signal.removeEventListener("abort", abort);
  }
}

async function cloudToken(url, signal, rejected) {
  const cloud = await readCloud(url);
  const token = trimStr(cloud?.token);
  if (trimStr(cloud?.refresh_token) === undefined) return token;
  const left = cloud.expires_at * 1000 - Date.now();
  const due = token === rejected || left <= REFRESH_LEEWAY_MS;
  if (!due) return token;
  const refreshed = refreshCloud(cloud.url);
  if (token !== rejected && left > 0) return token;
  await untilAborted(refreshed, signal);
  return trimStr((await readCloud(url))?.token);
}

async function authFetch(url, init, token) {
  const send = (tok) =>
    fetch(url, {
      ...init,
      headers: { ...init.headers, ...(tok === undefined ? {} : { authorization: `Bearer ${tok}` }) },
    });
  if (token !== undefined) return send(token);
  const cur = await cloudToken(url, init.signal);
  const res = await send(cur);
  if (res.status !== 401 || cur === undefined) return res;
  const next = await cloudToken(url, init.signal, cur);
  return next === undefined || next === cur ? res : send(next);
}

const EVENTS = [
  "session_start",
  "before_prompt_build",
  "before_tool_call",
  "after_tool_call",
  "before_compaction",
  "llm_output",
  "agent_end",
  "session_end",
];

const TOOL_NAMES = [
  "superaligned_recall",
  "superaligned_search",
  "superaligned_traverse",
  "superaligned_apply",
];

const GROUP_SESSION_RE = /(?:^|:)([^:]+):(?:group|channel):(.+)$/i;
const GROUP_MARKER_RE = /:(?:group|channel):/i;

function isRecord(value) {
  return typeof value === "object" && value !== null && !Array.isArray(value);
}

function trimStr(value) {
  if (typeof value !== "string") return undefined;
  const text = value.trim();
  return text.length > 0 ? text : undefined;
}

function optionalInt(value) {
  return typeof value === "number" && Number.isInteger(value) ? value : undefined;
}

function optionalBoundedInt(value, min, max, toolName, fieldName) {
  if (value === undefined) return undefined;
  if (typeof value !== "number" || !Number.isInteger(value) || value < min || value > max) {
    throw new Error(`${toolName} ${fieldName} must be an integer between ${min} and ${max}`);
  }
  return value;
}

function optionalBoundedNumber(value, min, max, toolName, fieldName) {
  if (value === undefined) return undefined;
  if (typeof value !== "number" || !Number.isFinite(value) || value < min || value > max) {
    throw new Error(`${toolName} ${fieldName} must be a number between ${min} and ${max}`);
  }
  return value;
}

function optionalStringArray(value, toolName, fieldName) {
  if (value === undefined) return undefined;
  if (!Array.isArray(value)) {
    if (toolName && fieldName) {
      throw new Error(`${toolName} ${fieldName} must be an array of non-empty strings`);
    }
    return undefined;
  }
  const out = [];
  for (const item of value) {
    const text = trimStr(item);
    if (text === undefined) {
      if (toolName && fieldName) {
        throw new Error(`${toolName} ${fieldName} entries must be non-empty strings`);
      }
      continue;
    }
    out.push(text);
  }
  return out;
}

function basename(path) {
  if (typeof path !== "string") return undefined;
  const parts = path.split(/[/\\]/);
  for (let idx = parts.length - 1; idx >= 0; idx -= 1) {
    const part = parts[idx];
    if (part !== undefined && part.length > 0) return part;
  }
  return undefined;
}

function peerOf(source) {
  if (!isRecord(source)) return undefined;
  if (typeof source.peer === "string") return trimStr(source.peer);
  if (isRecord(source.peer)) {
    const nested = trimStr(source.peer.id);
    if (nested !== undefined) return nested;
  }
  return (
    trimStr(source.peerId) ??
    trimStr(source.groupId) ??
    trimStr(source.conversationId) ??
    trimStr(source.nativeChannelId)
  );
}

function resolveScope(event, ctx, fallbackSessionId, allowDmInGroups) {
  const sessionKey = trimStr(event?.sessionKey) ?? trimStr(ctx?.sessionKey);
  const agentId = trimStr(event?.agentId) ?? trimStr(ctx?.agentId);
  const explicitChannel =
    trimStr(event?.channel) ??
    trimStr(ctx?.channel) ??
    trimStr(event?.channelId) ??
    trimStr(ctx?.channelId) ??
    trimStr(event?.messageProvider) ??
    trimStr(ctx?.messageProvider) ??
    trimStr(event?.messageChannel) ??
    trimStr(ctx?.messageChannel);
  const chatType = trimStr(event?.chatType) ?? trimStr(ctx?.chatType);
  const explicitPeer = peerOf(event) ?? peerOf(ctx);

  const sessionForMatch =
    sessionKey ?? trimStr(event?.sessionId) ?? trimStr(ctx?.sessionId) ?? trimStr(fallbackSessionId);
  const sessionMatch = sessionForMatch === undefined ? null : GROUP_SESSION_RE.exec(sessionForMatch);
  const hasGroupMarker = sessionForMatch !== undefined && GROUP_MARKER_RE.test(sessionForMatch);
  const channel = explicitChannel ?? trimStr(sessionMatch?.[1]);
  const peer = explicitPeer ?? trimStr(sessionMatch?.[2]);

  const normalizedChatType = chatType?.toLowerCase();
  const explicitIsGroup =
    typeof event?.isGroup === "boolean"
      ? event.isGroup
      : typeof ctx?.isGroup === "boolean"
        ? ctx.isGroup
        : undefined;
  const inferredGroup =
    normalizedChatType === "group" ||
    normalizedChatType === "channel" ||
    trimStr(event?.groupId) !== undefined ||
    trimStr(ctx?.groupId) !== undefined ||
    hasGroupMarker;
  const isGroup = explicitIsGroup ?? (inferredGroup ? true : undefined);
  const isGroupChat = explicitIsGroup === true || (explicitIsGroup !== false && inferredGroup);

  const workspaceDir = trimStr(event?.workspaceDir) ?? trimStr(ctx?.workspaceDir);
  const cwd = trimStr(event?.cwd) ?? trimStr(ctx?.cwd) ?? workspaceDir;
  const baseWorkspace =
    trimStr(event?.workspace) ??
    trimStr(event?.repo) ??
    trimStr(ctx?.workspace) ??
    trimStr(ctx?.repo) ??
    basename(cwd);
  const sessionFallback =
    sessionKey ?? trimStr(event?.sessionId) ?? trimStr(ctx?.sessionId) ?? fallbackSessionId;
  const workspace =
    isGroupChat && !allowDmInGroups
      ? `openclaw:group:${channel || "default"}:${peer || sessionFallback}`
      : baseWorkspace;

  return {
    isGroupChat,
    workspace,
    sessionKey,
    agentId,
    channel,
    chatType,
    isGroup,
    peer,
    workspaceDir,
    cwd,
  };
}

function buildHookPayload(event, ctx) {
  const sessionId =
    trimStr(event?.sessionId) ??
    trimStr(ctx?.sessionId) ??
    trimStr(event?.sessionKey) ??
    trimStr(ctx?.sessionKey);
  if (sessionId === undefined) return undefined;
  const scope = resolveScope(event, ctx, sessionId, true);
  const workspace = trimStr(event?.workspace) ?? trimStr(ctx?.workspace);
  const repo = trimStr(event?.repo) ?? trimStr(ctx?.repo);
  return {
    ...(event ?? {}),
    sessionId,
    ...(scope.sessionKey === undefined ? {} : { sessionKey: scope.sessionKey }),
    ...(scope.agentId === undefined ? {} : { agentId: scope.agentId }),
    ...(scope.channel === undefined ? {} : { channel: scope.channel }),
    ...(scope.chatType === undefined ? {} : { chatType: scope.chatType }),
    ...(scope.isGroup === undefined ? {} : { isGroup: scope.isGroup }),
    ...(scope.peer === undefined ? {} : { peer: scope.peer }),
    ...(scope.workspaceDir === undefined ? {} : { workspaceDir: scope.workspaceDir }),
    ...(scope.cwd === undefined ? {} : { cwd: scope.cwd }),
    ...(workspace === undefined ? {} : { workspace }),
    ...(repo === undefined ? {} : { repo }),
  };
}

function unpackExecuteArgs(arg1, arg2, arg3) {
  if (isRecord(arg1)) {
    return {
      params: arg1,
      legacyCtx: isRecord(arg2) ? arg2 : undefined,
      signal: arg3 instanceof AbortSignal ? arg3 : undefined,
    };
  }
  return {
    params: isRecord(arg2) ? arg2 : undefined,
    legacyCtx: undefined,
    signal: arg3 instanceof AbortSignal ? arg3 : undefined,
  };
}

function toolResult(details) {
  return {
    content: [{ type: "text", text: JSON.stringify(details, null, 2) }],
    details,
  };
}

function combineSignal(timeoutMs, signal) {
  const timeoutSignal = AbortSignal.timeout(timeoutMs);
  if (!signal) return timeoutSignal;
  if (typeof AbortSignal.any === "function") {
    return AbortSignal.any([timeoutSignal, signal]);
  }
  return signal;
}

export default {
  id: PLUGIN_ID,
  register(api) {
    const pluginId = trimStr(api?.id) ?? PLUGIN_ID;
    const cfg =
      api?.pluginConfig ??
      api?.config?.plugins?.entries?.[pluginId]?.config ??
      api?.config?.plugins?.entries?.superaligned?.config ??
      {};
    const apiBase = (
      trimStr(cfg.url) ??
      trimStr(process.env.SUPERALIGNED_URL) ??
      "http://127.0.0.1:8787"
    ).replace(/\/+$/, "");
    const apiToken =
      trimStr(cfg.token) ??
      trimStr(process.env.SUPERALIGNED_TOKEN);
    const rawAclpUrl = trimStr(cfg.aclpUrl) ?? trimStr(process.env.SUPERALIGNED_ACLP_URL);
    const aclpBase = rawAclpUrl === undefined ? undefined : rawAclpUrl.replace(/\/+$/, "");
    const aclpToken =
      trimStr(cfg.aclpToken) ??
      trimStr(process.env.SUPERALIGNED_ACLP_TOKEN) ??
      trimStr(process.env.SUPERALIGNED_WORKER_TOKEN) ??
      apiToken;
    const defaultGraph =
      trimStr(cfg.graph) ??
      trimStr(process.env.SUPERALIGNED_GRAPH) ??
      "default";
    const allowDmInGroups = cfg.allowDmInGroups === true;
    const defaultRecallLimit = optionalInt(cfg.recallLimit) ?? 8;
    const defaultTimeoutMs = optionalInt(cfg.timeoutMs) ?? 15000;

    function aclpHookUrl(base, name) {
      const normalized = base.replace(/\/+$/, "");
      const hookPath = normalized.endsWith("/hooks/openclaw")
        ? normalized
        : normalized.endsWith("/aclp")
          ? `${normalized}/hooks/openclaw`
          : `${normalized}/aclp/hooks/openclaw`;
      return `${hookPath}?event=${encodeURIComponent(name)}`;
    }

    async function postHook(name, payload, timeoutMs = defaultTimeoutMs) {
      try {
        const res = await authFetch(aclpHookUrl(aclpBase, name), {
            method: "POST",
            headers: { "content-type": "application/json" },
            body: JSON.stringify(payload ?? {}),
            signal: AbortSignal.timeout(timeoutMs),
          },
          aclpToken,
        );
        if (!res.ok) return {};
        const text = (await res.text()).trim();
        return text ? JSON.parse(text) : {};
      } catch {
        return {};
      }
    }

    async function dispatchHook(name, payload) {
      if (aclpBase !== undefined) {
        return postHook(name, payload);
      }
      return invokeHook(name, payload);
    }

    for (const name of EVENTS) {
      api?.on?.(name, async (event, ctx) => {
        const payload = buildHookPayload(event, ctx);
        if (payload === undefined) return undefined;
        const reply = await dispatchHook(name, payload);
        if (name === "before_prompt_build") {
          if (reply?.blocked) {
            return { block: true, blockReason: reply.blocked };
          }
          if (reply?.context) {
            return { prependContext: reply.context };
          }
        }
        if (name === "before_tool_call" && reply?.blocked) {
          return { block: true, blockReason: reply.blocked };
        }
        return undefined;
      });
    }

    if (typeof api?.registerTool !== "function") {
      return;
    }

    function errorText(error) {
      return error instanceof Error ? error.message : String(error);
    }

    function isCancelledError(error, signal) {
      return signal?.aborted === true || error?.name === "AbortError" || error?._tag === "CancelledError";
    }

    function isNotFoundError(error) {
      return error?.status === 404 || error?.code === "not_found" || error?._tag === "NotFound";
    }

    function unavailableToolResult(toolName, error) {
      const message = errorText(error);
      return {
        content: [{ type: "text", text: `${toolName} is unavailable: ${message}` }],
        details: { unavailable: true, error: message },
      };
    }

    async function apiRequest(method, path, body = undefined, timeoutMs = defaultTimeoutMs, signal = undefined) {
      const headers = {};
      if (body !== undefined) {
        headers["content-type"] = "application/json";
      }
      const res = await authFetch(`${apiBase}${path}`, {
        method,
        headers,
        ...(body === undefined ? {} : { body: JSON.stringify(body) }),
        signal: combineSignal(timeoutMs, signal),
      }, apiToken);
      const text = await res.text();
      let parsed = {};
      if (text.trim().length > 0) {
        try {
          parsed = JSON.parse(text);
        } catch {
          parsed = { raw: text };
        }
      }
      if (!res.ok) {
        const msg = parsed?.error?.message ?? `Superaligned HTTP ${res.status}`;
        const err = new Error(msg);
        err.status = res.status;
        if (typeof parsed?.error?.code === "string") {
          err.code = parsed.error.code;
        }
        throw err;
      }
      return parsed;
    }

    function apiGet(path, timeoutMs = defaultTimeoutMs, signal = undefined) {
      return apiRequest("GET", path, undefined, timeoutMs, signal);
    }

    function apiPost(path, body, timeoutMs = defaultTimeoutMs, signal = undefined) {
      return apiRequest("POST", path, body, timeoutMs, signal);
    }

    function isNodeInWorkspace(graph, nodeId, requiredWorkspace, signal, cache) {
      const normalizedId = trimStr(nodeId);
      if (normalizedId === undefined) {
        return Promise.resolve(false);
      }
      const cached = cache?.get(normalizedId);
      if (cached !== undefined) {
        return cached;
      }
      const lookup = (async () => {
        try {
          const node = await apiGet(
            `/v1/graphs/${encodeURIComponent(graph)}/nodes/${encodeURIComponent(normalizedId)}`,
            defaultTimeoutMs,
            signal,
          );
          return trimStr(node?.properties?.workspace) === requiredWorkspace;
        } catch (error) {
          if (isCancelledError(error, signal)) {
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
    }

    async function filterRecallResultByWorkspace(graph, data, requiredWorkspace, signal) {
      if (!isRecord(data)) {
        return data;
      }
      if (!Array.isArray(data.memories)) {
        return {
          ...data,
          context: "",
          includedMemories: [],
          memories: [],
        };
      }
      const workspaceCache = new Map();
      const checks = await Promise.all(
        data.memories.map(async (mem) => {
          if (typeof mem?.workspace === "string") {
            return mem.workspace.trim() === requiredWorkspace ? mem : undefined;
          }
          const memId = trimStr(mem?.id);
          if (memId === undefined) {
            return undefined;
          }
          const allowed = await isNodeInWorkspace(graph, memId, requiredWorkspace, signal, workspaceCache);
          return allowed ? mem : undefined;
        }),
      );
      const filtered = checks.filter((mem) => mem !== undefined);
      const allowedIds = new Set(
        filtered.map((mem) => trimStr(mem?.id)).filter((id) => id !== undefined),
      );
      const next = { ...data };
      if (Array.isArray(data.includedMemories)) {
        next.includedMemories = data.includedMemories.filter((item) => {
          const itemId = trimStr(item?.id);
          return itemId !== undefined && allowedIds.has(itemId);
        });
      }
      if (filtered.length !== data.memories.length) {
        next.memories = filtered;
        if (typeof data.context === "string") {
          next.context =
            data.context.length === 0
              ? ""
              : filtered
                  .map((mem) => trimStr(mem?.content))
                  .filter((line) => line !== undefined)
                  .join("\n");
        }
        if (isRecord(data.trace)) {
          const filterScored = (entries) =>
            Array.isArray(entries)
              ? entries.filter((entry) => {
                  const id = trimStr(entry?.id);
                  return id !== undefined && allowedIds.has(id);
                })
              : entries;
          next.trace = {
            ...data.trace,
            ...(data.trace.lexical === undefined ? {} : { lexical: filterScored(data.trace.lexical) }),
            ...(data.trace.merged === undefined ? {} : { merged: filterScored(data.trace.merged) }),
            ...(data.trace.walk === undefined ? {} : { walk: filterScored(data.trace.walk) }),
            ...(data.trace.ranked === undefined ? {} : { ranked: filterScored(data.trace.ranked) }),
            ...(data.trace.selected === undefined ? {} : { selected: filterScored(data.trace.selected) }),
          };
        }
      }
      return next;
    }

    function filterSearchResultByWorkspace(data, requiredWorkspace) {
      if (!isRecord(data) || !Array.isArray(data.hits)) {
        return data;
      }
      const filteredHits = data.hits.filter((hit) => {
        const ws = hit?.node?.properties?.workspace;
        return typeof ws === "string" && ws.trim() === requiredWorkspace;
      });
      if (filteredHits.length === data.hits.length) {
        return data;
      }
      return { ...data, hits: filteredHits };
    }

    function emptyTraversalResult(graph) {
      return {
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
      };
    }

    function assertSameGroupWorkspace(label, value, requiredWorkspace) {
      if (value === undefined || value === null) {
        return;
      }
      if (typeof value !== "string" || value.trim() !== requiredWorkspace) {
        throw new Error(
          `superaligned_apply cannot target another workspace (${label}) from an isolated group chat`,
        );
      }
    }

    function sanitizeBatchOperationsForGroup(rawOperations, requiredWorkspace, trustedSessionKey) {
      const sanitized = [];
      for (let idx = 0; idx < rawOperations.length; idx += 1) {
        const entry = rawOperations[idx];
        if (!isRecord(entry)) {
          throw new Error("superaligned_apply operations must be a non-empty array of objects");
        }
        const opName = trimStr(entry.op);
        if (opName === "write") {
          if (isRecord(entry.structured_attributes)) {
            assertSameGroupWorkspace(
              `operations[${idx}].structured_attributes.workspace`,
              entry.structured_attributes.workspace,
              requiredWorkspace,
            );
          }
          const next = { ...entry, workspace: requiredWorkspace };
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
          assertSameGroupWorkspace(
            `operations[${idx}].patch.workspace`,
            entry.patch.workspace,
            requiredWorkspace,
          );
        }
        sanitized.push(entry);
      }
      return sanitized;
    }

    function mergeTrustedContext(toolCtx, legacyCtx) {
      if (toolCtx === undefined) return legacyCtx;
      if (legacyCtx === undefined) return toolCtx;
      const toolGroup = resolveScope({}, toolCtx, "openclaw-tool", allowDmInGroups);
      if (toolGroup.isGroupChat) {
        return toolCtx;
      }
      const merged = { ...legacyCtx, ...toolCtx };
      if (trimStr(toolCtx?.sessionKey) !== undefined || trimStr(toolCtx?.sessionId) !== undefined) {
        if (trimStr(toolCtx?.sessionKey) === undefined) delete merged.sessionKey;
        if (trimStr(toolCtx?.sessionId) === undefined) delete merged.sessionId;
      }
      return merged;
    }

    function toolScope(toolCtx, legacyCtx, paramSessionKey) {
      const effectiveCtx = mergeTrustedContext(toolCtx, legacyCtx);
      const ctxSessionKey = trimStr(effectiveCtx?.sessionKey) ?? trimStr(effectiveCtx?.sessionId);
      let scope = resolveScope(
        {},
        effectiveCtx,
        ctxSessionKey ?? "openclaw-tool",
        allowDmInGroups,
      );
      if (!scope.isGroupChat && ctxSessionKey === undefined && paramSessionKey !== undefined) {
        scope = resolveScope(
          { sessionKey: paramSessionKey },
          effectiveCtx,
          paramSessionKey,
          allowDmInGroups,
        );
      }
      const isIsolatedGroup = scope.isGroupChat && !allowDmInGroups;
      const sessionKey = isIsolatedGroup ? ctxSessionKey : (paramSessionKey ?? ctxSessionKey);
      return { scope, isIsolatedGroup, sessionKey };
    }

    function buildTools(toolCtx) {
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
          execute: async (toolCallId, params, signal, _onUpdate) => {
            const { params: args, legacyCtx, signal: reqSignal } = unpackExecuteArgs(
              toolCallId,
              params,
              signal,
            );
            if (!isRecord(args)) {
              throw new Error("superaligned_recall requires a parameter object");
            }
            const prompt = trimStr(args.prompt);
            if (prompt === undefined) {
              throw new Error("superaligned_recall requires a non-empty prompt");
            }
            const paramSessionKey = trimStr(args.sessionKey);
            const { scope, isIsolatedGroup, sessionKey } = toolScope(
              toolCtx,
              legacyCtx,
              paramSessionKey,
            );
            const graph = isIsolatedGroup ? defaultGraph : (trimStr(args.graph) ?? defaultGraph);
            const limit =
              optionalBoundedInt(args.limit, 1, 50, "superaligned_recall", "limit") ??
              defaultRecallLimit;
            const workspace = isIsolatedGroup
              ? scope.workspace
              : (trimStr(args.workspace) ?? scope.workspace);
            const principal = trimStr(args.principal);
            const minRelevance = optionalBoundedNumber(
              args.minRelevance,
              0,
              1,
              "superaligned_recall",
              "minRelevance",
            );
            const strictWorkspace = isIsolatedGroup
              ? true
              : typeof args.strictWorkspace === "boolean"
                ? args.strictWorkspace
                : undefined;
            const asOf = trimStr(args.asOf);
            const budgetTokens = optionalBoundedInt(
              args.budgetTokens,
              1,
              1000000,
              "superaligned_recall",
              "budgetTokens",
            );
            const includeSource = isIsolatedGroup
              ? false
              : typeof args.includeSource === "boolean"
                ? args.includeSource
                : undefined;
            try {
              const rawData = await apiPost(
                `/v1/graphs/${encodeURIComponent(graph)}/recalls`,
                {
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
                  ...(typeof args.includeArchived === "boolean"
                    ? { includeArchived: args.includeArchived }
                    : {}),
                  ...(typeof args.includeCandidates === "boolean"
                    ? { includeCandidates: args.includeCandidates }
                    : {}),
                  ...(includeSource === undefined ? {} : { includeSource }),
                  ...(typeof args.includeContext === "boolean"
                    ? { includeContext: args.includeContext }
                    : {}),
                  ...(typeof args.trace === "boolean"
                    ? { trace: args.trace, fullTrace: args.trace }
                    : {}),
                },
                defaultTimeoutMs,
                reqSignal,
              );
              const data =
                isIsolatedGroup && scope.workspace !== undefined
                  ? await filterRecallResultByWorkspace(graph, rawData, scope.workspace, reqSignal)
                  : rawData;
              return toolResult(data);
            } catch (error) {
              if (isCancelledError(error, reqSignal)) {
                throw error;
              }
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
          execute: async (toolCallId, params, signal, _onUpdate) => {
            const { params: args, legacyCtx, signal: reqSignal } = unpackExecuteArgs(
              toolCallId,
              params,
              signal,
            );
            if (!isRecord(args)) {
              throw new Error("superaligned_search requires a parameter object");
            }
            const text = trimStr(args.text);
            if (text === undefined) {
              throw new Error("superaligned_search requires a non-empty text query");
            }
            const { scope, isIsolatedGroup } = toolScope(toolCtx, legacyCtx, undefined);
            const graph = isIsolatedGroup ? defaultGraph : (trimStr(args.graph) ?? defaultGraph);
            const limit = optionalBoundedInt(args.limit, 1, 1000, "superaligned_search", "limit");
            const asOf = trimStr(args.asOf);
            const revision = optionalBoundedInt(
              args.revision,
              0,
              Number.MAX_SAFE_INTEGER,
              "superaligned_search",
              "revision",
            );
            try {
              const rawData = await apiPost(
                `/v1/graphs/${encodeURIComponent(graph)}/search/lexical`,
                {
                  text,
                  ...(limit === undefined ? {} : { limit }),
                  ...(asOf === undefined ? {} : { as_of: asOf }),
                  ...(revision === undefined ? {} : { revision }),
                },
                defaultTimeoutMs,
                reqSignal,
              );
              const data =
                isIsolatedGroup && scope.workspace !== undefined
                  ? filterSearchResultByWorkspace(rawData, scope.workspace)
                  : rawData;
              return toolResult(data);
            } catch (error) {
              if (isCancelledError(error, reqSignal)) {
                throw error;
              }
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
          execute: async (toolCallId, params, signal, _onUpdate) => {
            const { params: args, legacyCtx, signal: reqSignal } = unpackExecuteArgs(
              toolCallId,
              params,
              signal,
            );
            if (!isRecord(args)) {
              throw new Error("superaligned_traverse requires a parameter object");
            }
            const seeds = optionalStringArray(args.seeds, "superaligned_traverse", "seeds");
            if (seeds === undefined || seeds.length === 0) {
              throw new Error("superaligned_traverse requires at least one seed node ID");
            }
            const { scope, isIsolatedGroup } = toolScope(toolCtx, legacyCtx, undefined);
            const graph = isIsolatedGroup ? defaultGraph : (trimStr(args.graph) ?? defaultGraph);
            const edgeTypes = optionalStringArray(
              args.edgeTypes,
              "superaligned_traverse",
              "edgeTypes",
            );
            if (
              args.direction !== undefined &&
              args.direction !== "outgoing" &&
              args.direction !== "incoming" &&
              args.direction !== "both"
            ) {
              throw new Error("superaligned_traverse direction must be outgoing, incoming, or both");
            }
            const direction = args.direction;
            const maxHops = optionalBoundedInt(
              args.maxHops,
              0,
              100,
              "superaligned_traverse",
              "maxHops",
            );
            const maxNodes = optionalBoundedInt(
              args.maxNodes,
              1,
              10000,
              "superaligned_traverse",
              "maxNodes",
            );
            try {
              if (isIsolatedGroup && scope.workspace !== undefined) {
                const workspaceCache = new Map();
                const seedChecks = await Promise.all(
                  seeds.map((seed) =>
                    isNodeInWorkspace(graph, seed, scope.workspace, reqSignal, workspaceCache),
                  ),
                );
                const validSeeds = seeds.filter((_seed, idx) => seedChecks[idx] === true);
                if (validSeeds.length === 0) {
                  return toolResult(emptyTraversalResult(graph));
                }
                const rawData = await apiPost(
                  `/v1/graphs/${encodeURIComponent(graph)}/traverse`,
                  {
                    seeds: validSeeds,
                    ...(edgeTypes === undefined ? {} : { edge_types: edgeTypes }),
                    ...(direction === undefined ? {} : { direction }),
                    ...(maxHops === undefined ? {} : { max_hops: maxHops }),
                    ...(maxNodes === undefined ? {} : { max_nodes: maxNodes }),
                  },
                  defaultTimeoutMs,
                  reqSignal,
                );
                if (isRecord(rawData) && Array.isArray(rawData.hits)) {
                  const hitChecks = await Promise.all(
                    rawData.hits.map((hit) =>
                      isNodeInWorkspace(graph, hit?.id, scope.workspace, reqSignal, workspaceCache),
                    ),
                  );
                  const filteredHits = rawData.hits.filter((_hit, idx) => hitChecks[idx] === true);
                  if (filteredHits.length !== rawData.hits.length) {
                    return toolResult({ ...rawData, hits: filteredHits });
                  }
                }
                return toolResult(rawData);
              }
              const data = await apiPost(
                `/v1/graphs/${encodeURIComponent(graph)}/traverse`,
                {
                  seeds,
                  ...(edgeTypes === undefined ? {} : { edge_types: edgeTypes }),
                  ...(direction === undefined ? {} : { direction }),
                  ...(maxHops === undefined ? {} : { max_hops: maxHops }),
                  ...(maxNodes === undefined ? {} : { max_nodes: maxNodes }),
                },
                defaultTimeoutMs,
                reqSignal,
              );
              return toolResult(data);
            } catch (error) {
              if (isCancelledError(error, reqSignal)) {
                throw error;
              }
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
          execute: async (toolCallId, params, signal, _onUpdate) => {
            const { params: args, legacyCtx, signal: reqSignal } = unpackExecuteArgs(
              toolCallId,
              params,
              signal,
            );
            if (!isRecord(args)) {
              throw new Error("superaligned_apply requires a parameter object");
            }
            const paramSessionKey = trimStr(args.sessionKey);
            const { scope, isIsolatedGroup, sessionKey } = toolScope(
              toolCtx,
              legacyCtx,
              paramSessionKey,
            );
            const graph = isIsolatedGroup ? defaultGraph : (trimStr(args.graph) ?? defaultGraph);
            const idempotencyKey = trimStr(args.idempotencyKey);
            if (args.operations !== undefined) {
              if (!Array.isArray(args.operations) || args.operations.length === 0) {
                throw new Error("superaligned_apply operations must be a non-empty array of objects");
              }
              const operations = [];
              if (isIsolatedGroup && scope.workspace !== undefined) {
                operations.push(
                  ...sanitizeBatchOperationsForGroup(args.operations, scope.workspace, sessionKey),
                );
              } else {
                for (const entry of args.operations) {
                  if (!isRecord(entry)) {
                    throw new Error("superaligned_apply operations must be a non-empty array of objects");
                  }
                  operations.push(entry);
                }
              }
              try {
                const data = await apiPost(
                  `/v1/graphs/${encodeURIComponent(graph)}/apply`,
                  {
                    operations,
                    ...(sessionKey === undefined ? {} : { session_key: sessionKey }),
                    ...(idempotencyKey === undefined ? {} : { idempotency_key: idempotencyKey }),
                  },
                  defaultTimeoutMs,
                  reqSignal,
                );
                return toolResult(data);
              } catch (error) {
                if (isCancelledError(error, reqSignal)) {
                  throw error;
                }
                return unavailableToolResult("superaligned_apply", error);
              }
            }
            const content = trimStr(args.content);
            if (content === undefined) {
              throw new Error("superaligned_apply requires either operations or content");
            }
            const category = trimStr(args.category) ?? "fact";
            const workspace = isIsolatedGroup
              ? scope.workspace
              : (trimStr(args.workspace) ?? scope.workspace);
            const entityRef = trimStr(args.entityRef);
            const op = {
              op: "write",
              content,
              category,
              ...(sessionKey === undefined ? {} : { session_key: sessionKey }),
              ...(workspace === undefined ? {} : { workspace }),
              ...(entityRef === undefined ? {} : { entity_ref: entityRef }),
            };
            try {
              const data = await apiPost(
                `/v1/graphs/${encodeURIComponent(graph)}/apply`,
                {
                  operations: [op],
                  ...(sessionKey === undefined ? {} : { session_key: sessionKey }),
                  ...(idempotencyKey === undefined ? {} : { idempotency_key: idempotencyKey }),
                },
                defaultTimeoutMs,
                reqSignal,
              );
              return toolResult(data);
            } catch (error) {
              if (isCancelledError(error, reqSignal)) {
                throw error;
              }
              return unavailableToolResult("superaligned_apply", error);
            }
          },
        },
      ];
    }

    api.registerTool((toolCtx) => buildTools(toolCtx), { names: TOOL_NAMES });
  },
};
"#;

#[must_use]
pub fn openclaw_plugin_file(runtime: &HookRuntime) -> String {
    let header = js_header(HarnessId::Openclaw);
    let helper = js_invoke_helper(runtime, HarnessId::Openclaw);
    let (bin, _) = runtime.mcp_command_and_args(HarnessId::Openclaw);
    let bin = json_str(&bin);
    format!("{header}\n{helper}\nconst SUPERALIGNED_BIN = {bin};\n{OPENCLAW_PLUGIN_BODY}")
}

#[must_use]
pub fn amp_plugin_file(runtime: &HookRuntime) -> String {
    let header = js_header(HarnessId::Amp);
    let helper = js_invoke_helper(runtime, HarnessId::Amp);
    format!(
        "{header}\n{helper}\nexport default function aclpAmp(amp: any) {{\n  const threads = new Set<string>();\n  const send = async (name: string, event: any) => {{\n    const threadId = event?.thread?.id;\n    if (typeof threadId !== \"string\" || threadId === \"\") return undefined;\n    threads.add(threadId);\n    const tool = event?.tool;\n    return invokeHook(name, {{\n      threadId,\n      message: event?.message,\n      response: event?.response,\n      text: event?.text,\n      messages: event?.messages,\n      tool: typeof tool === \"string\" ? tool : tool?.name,\n      toolUseID: event?.toolUseID ?? tool?.id,\n      input: event?.input ?? tool?.input,\n      output: event?.output,\n      status: event?.status,\n      cwd: event?.cwd ?? process.cwd(),\n    }});\n  }};\n  for (const name of [\"session.start\", \"tool.result\", \"agent.end\"]) {{\n    amp?.on?.(name, async (event: any) => {{ await send(name, event); return undefined; }});\n  }}\n  amp?.on?.(\"tool.call\", async (event: any) => {{\n    const reply: any = await send(\"tool.call\", event);\n    if (reply?.blocked) {{\n      return {{ action: \"reject-and-continue\", message: `ACLP blocked this tool: ${{reply.blocked}}` }};\n    }}\n    return undefined;\n  }});\n  amp?.on?.(\"agent.start\", async (event: any) => {{\n    const reply: any = await send(\"agent.start\", event);\n    if (reply?.blocked) {{\n      return {{ action: \"block\", message: `ACLP blocked this prompt: ${{reply.blocked}}` }};\n    }}\n    if (!reply?.context) return undefined;\n    return {{ message: {{ content: reply.context, display: false }} }};\n  }});\n  amp?.onDispose?.(async () => {{\n    const ids = [...threads];\n    threads.clear();\n    await Promise.all(ids.map((threadId) => invokeHook(\"session.end\", {{ threadId, cwd: process.cwd() }})));\n  }});\n}}\n"
    )
}

#[must_use]
pub fn cline_plugin_file(runtime: &HookRuntime) -> String {
    let header = js_header(HarnessId::ClineCli);
    let helper = js_invoke_helper(runtime, HarnessId::ClineCli);
    format!(
        "{header}\n{helper}\nconst extractText = (content: any): string => {{\n  if (typeof content === \"string\") return content;\n  if (!Array.isArray(content)) return \"\";\n  return content\n    .filter((b: any) => b && (b.type === \"text\" || b.type === \"output_text\") && typeof b.text === \"string\")\n    .map((b: any) => b.text)\n    .join(\"\\n\");\n}};\n\nconst cwdOf = (ctx: any): string => ctx?.workingDirectory ?? ctx?.cwd ?? process.cwd();\n\nexport default {{\n  name: \"aclp\",\n  manifest: {{ capabilities: [\"hooks\"] }},\n  setup(_api: any, ctx: any) {{\n    const sessionId = ctx?.session?.sessionId;\n    if (typeof sessionId === \"string\" && sessionId !== \"\") {{\n      void invokeHook(\"session.start\", {{ sessionId, cwd: cwdOf(ctx) }});\n      ctx?.onDispose?.(async () => {{ await invokeHook(\"session.end\", {{ sessionId, cwd: cwdOf(ctx) }}); }});\n    }}\n    (this as any)._sessionId = sessionId;\n  }},\n  hooks: {{\n    async beforeModel(ctx: any) {{\n      const sessionId = ctx?.session?.sessionId;\n      const messages = ctx?.request?.messages;\n      if (!sessionId || !Array.isArray(messages)) return undefined;\n      for (let i = messages.length - 1; i >= 0; i--) {{\n        const m = messages[i];\n        if (m?.role === \"user\" && m?.metadata?.source !== \"aclp\") {{\n          const prompt = extractText(m.content);\n          if (!prompt.trim()) return undefined;\n          const reply: any = await invokeHook(\"prompt\", {{ sessionId, prompt, cwd: cwdOf(ctx) }});\n          if (reply?.blocked) throw new Error(`ACLP blocked this prompt: ${{reply.blocked}}`);\n          if (!reply?.context) return undefined;\n          const injected = {{ role: \"user\", content: [{{ type: \"text\", text: reply.context }}], metadata: {{ source: \"aclp\" }} }};\n          return {{ messages: [...messages.slice(0, i), injected, ...messages.slice(i)] }};\n        }}\n      }}\n      return undefined;\n    }},\n    async beforeTool(ctx: any) {{\n      const reply: any = await invokeHook(\"tool.before\", {{ sessionId: ctx?.session?.sessionId, toolName: ctx?.toolCall?.toolName, toolCallId: ctx?.toolCall?.toolCallId, input: ctx?.input, cwd: cwdOf(ctx) }});\n      if (reply?.blocked) throw new Error(`ACLP blocked this tool: ${{reply.blocked}}`);\n    }},\n    async afterTool(ctx: any) {{\n      await invokeHook(\"tool.after\", {{ sessionId: ctx?.session?.sessionId, toolName: ctx?.toolCall?.toolName, toolCallId: ctx?.toolCall?.toolCallId, input: ctx?.input, isError: ctx?.result?.isError === true, output: ctx?.result?.output, cwd: cwdOf(ctx) }});\n    }},\n    async afterRun(ctx: any) {{\n      await invokeHook(\"run.after\", {{\n        sessionId: ctx?.session?.sessionId,\n        usage: ctx?.result?.usage,\n        response: ctx?.result?.text ?? ctx?.result?.output ?? ctx?.result?.response,\n        messages: ctx?.result?.messages,\n        cwd: cwdOf(ctx),\n      }});\n    }},\n    async onEvent(event: any) {{\n      if ([\"context.compact\", \"compaction.started\", \"PreCompact\"].includes(event?.type)) {{\n        await invokeHook(\"context.compact\", {{ sessionId: event?.sessionId, reason: event?.reason ?? event?.trigger, cwd: event?.workingDirectory ?? event?.cwd ?? process.cwd() }});\n      }}\n    }},\n  }},\n}};\n"
    )
}

#[must_use]
pub fn hermes_yaml(events: &[&str]) -> String {
    let mut lines = vec![
        format!("# {MANAGED}."),
        "name: aclp".to_owned(),
        format!("version: {VERSION}"),
        "description: Reports Hermes events to ACLP servers and adds their context to prompts."
            .to_owned(),
        "provides_hooks:".to_owned(),
    ];
    for ev in events {
        lines.push(format!("  - {ev}"));
    }
    format!("{}\n", lines.join("\n"))
}

#[must_use]
pub fn hermes_python_module(runtime: &HookRuntime) -> String {
    let argv = json_argv(&runtime.hook_argv);
    format!(
        "# {MANAGED}; reinstall with `superaligned connect hermes`.\nimport json\nimport os\nimport subprocess\n\nHOOK_ARGV = {argv}\n\n\ndef _fire(event, payload, timeout=10):\n    try:\n        done = subprocess.run(\n            [*HOOK_ARGV, \"hermes\", event],\n            input=json.dumps(payload, default=str),\n            capture_output=True,\n            text=True,\n            timeout=timeout,\n            creationflags=getattr(subprocess, \"CREATE_NO_WINDOW\", 0),\n        )\n        return json.loads(done.stdout or \"{{}}\")\n    except Exception:\n        return {{}}\n\n\ndef _session(kwargs):\n    return kwargs.get(\"session_id\") or kwargs.get(\"task_id\") or \"\"\n\n\ndef _cwd(kwargs):\n    val = kwargs.get(\"cwd\") or kwargs.get(\"working_directory\")\n    return val if isinstance(val, str) and val.strip() else os.getcwd()\n\n\ndef _extract_prompt(kwargs):\n    for key in (\"user_message\", \"prompt\"):\n        val = kwargs.get(key)\n        if isinstance(val, str) and val.strip():\n            return val\n    messages = kwargs.get(\"messages\")\n    if isinstance(messages, list):\n        for msg in reversed(messages):\n            if not isinstance(msg, dict) or msg.get(\"role\") != \"user\":\n                continue\n            content = msg.get(\"content\")\n            if isinstance(content, str) and content.strip():\n                return content\n            if isinstance(content, list):\n                parts = [\n                    b.get(\"text\", \"\")\n                    for b in content\n                    if isinstance(b, dict)\n                    and b.get(\"type\") in (\"text\", \"input_text\")\n                    and isinstance(b.get(\"text\"), str)\n                    and b.get(\"text\").strip()\n                ]\n                if parts:\n                    return \"\\n\".join(parts)\n            text = msg.get(\"text\")\n            if isinstance(text, str) and text.strip():\n                return text\n    return \"\"\n\n\ndef _on_session_start(**kwargs):\n    _fire(\"on_session_start\", {{\"session_id\": _session(kwargs), \"cwd\": _cwd(kwargs)}})\n\n\ndef _pre_llm_call(**kwargs):\n    reply = _fire(\"pre_llm_call\", {{\"session_id\": _session(kwargs), \"prompt\": _extract_prompt(kwargs), \"cwd\": _cwd(kwargs)}}, 15)\n    if reply.get(\"blocked\"):\n        return {{\"action\": \"block\", \"message\": \"ACLP blocked this prompt: \" + str(reply[\"blocked\"])}}\n    if reply.get(\"context\"):\n        return {{\"context\": reply[\"context\"]}}\n    return None\n\n\ndef _pre_tool_call(**kwargs):\n    reply = _fire(\"pre_tool_call\", {{\"session_id\": _session(kwargs), \"tool_name\": kwargs.get(\"tool_name\"), \"tool_input\": kwargs.get(\"args\"), \"cwd\": _cwd(kwargs)}})\n    if reply.get(\"blocked\"):\n        return {{\"action\": \"block\", \"message\": \"ACLP blocked this tool: \" + str(reply[\"blocked\"])}}\n    return None\n\n\ndef _post_tool_call(**kwargs):\n    _fire(\"post_tool_call\", {{\"session_id\": _session(kwargs), \"tool_name\": kwargs.get(\"tool_name\"), \"tool_input\": kwargs.get(\"args\"), \"tool_response\": kwargs.get(\"result\"), \"cwd\": _cwd(kwargs)}})\n\n\ndef _post_llm_call(**kwargs):\n    payload = {{\"session_id\": _session(kwargs), \"cwd\": _cwd(kwargs)}}\n    for key in (\"response\", \"assistant_message\", \"text\", \"messages\", \"output\"):\n        val = kwargs.get(key)\n        if val is not None:\n            payload[key] = val\n    _fire(\"post_llm_call\", payload)\n\n\ndef _subagent_start(**kwargs):\n    _fire(\"subagent_start\", {{\"session_id\": kwargs.get(\"parent_session_id\") or \"\", \"agent_id\": kwargs.get(\"child_subagent_id\") or kwargs.get(\"child_session_id\"), \"agent_type\": kwargs.get(\"child_role\")}})\n\n\ndef _subagent_stop(**kwargs):\n    _fire(\"subagent_stop\", {{\"session_id\": kwargs.get(\"parent_session_id\") or \"\", \"agent_id\": kwargs.get(\"child_subagent_id\") or kwargs.get(\"child_session_id\"), \"agent_type\": kwargs.get(\"child_role\")}})\n\n\ndef _on_session_end(**kwargs):\n    _fire(\"on_session_end\", {{\"session_id\": _session(kwargs), \"reason\": \"interrupted\" if kwargs.get(\"interrupted\") else \"completed\", \"cwd\": _cwd(kwargs)}})\n\n\ndef register(ctx):\n    ctx.register_hook(\"on_session_start\", _on_session_start)\n    ctx.register_hook(\"pre_llm_call\", _pre_llm_call)\n    ctx.register_hook(\"pre_tool_call\", _pre_tool_call)\n    ctx.register_hook(\"post_tool_call\", _post_tool_call)\n    ctx.register_hook(\"post_llm_call\", _post_llm_call)\n    ctx.register_hook(\"subagent_start\", _subagent_start)\n    ctx.register_hook(\"subagent_stop\", _subagent_stop)\n    ctx.register_hook(\"on_session_end\", _on_session_end)\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn plugin_files_point_reinstall_to_superaligned_connect() {
        let rt = HookRuntime::default();
        let opencode = opencode_plugin_file(&rt);
        assert!(opencode.contains("reinstall with `superaligned connect opencode`."));
        assert!(!opencode.contains("npx aclp install"));

        let pi = pi_extension_file(&rt, HarnessId::Pi);
        assert!(pi.contains("reinstall with `superaligned connect pi`."));
    }

    #[test]
    fn js_plugin_files_set_windows_hide_on_exec_file() {
        let rt = HookRuntime::default();
        let plugins = [
            ("opencode", opencode_plugin_file(&rt)),
            ("pi", pi_extension_file(&rt, HarnessId::Pi)),
            ("openclaw", openclaw_plugin_file(&rt)),
            ("amp", amp_plugin_file(&rt)),
            ("cline", cline_plugin_file(&rt)),
        ];
        for (name, src) in plugins {
            assert!(
                src.contains(
                    "{ timeout: timeoutMs, maxBuffer: 4 * 1024 * 1024, windowsHide: true }"
                ),
                "{name} plugin missing windowsHide: true"
            );
        }
    }

    #[cfg(unix)]
    #[test]
    fn js_helper_survives_a_hook_that_stops_reading_a_large_payload() {
        let node_ok = crate::process::command("node")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        if !node_ok {
            return;
        }
        let rt = HookRuntime {
            hook_argv: ["sh", "-c", "head -c 1 >/dev/null"]
                .map(str::to_owned)
                .to_vec(),
            ..HookRuntime::default()
        };
        let helper = js_invoke_helper(&rt, HarnessId::Pi);
        let script = format!(
            "{helper}\nconst reply = await invokeHook(\"agent_end\", {{ text: \"x\".repeat(6 * 1024 * 1024) }});\nprocess.stdout.write(JSON.stringify(reply));\n"
        );
        let out = crate::process::command("node")
            .args(["--input-type=module", "-e", &script])
            .output()
            .unwrap_or_else(|e| panic!("failed to run node: {e}"));
        assert!(
            out.status.success(),
            "node failed: {}",
            String::from_utf8_lossy(&out.stderr)
        );
        assert_eq!(String::from_utf8_lossy(&out.stdout), "{}");
    }

    #[test]
    fn hermes_python_module_sets_create_no_window_creationflags() {
        let rt = HookRuntime::default();
        let py = hermes_python_module(&rt);
        assert!(
            py.contains("creationflags=getattr(subprocess, \"CREATE_NO_WINDOW\", 0)"),
            "hermes plugin missing CREATE_NO_WINDOW creationflags"
        );
    }

    #[test]
    fn hermes_python_module_compiles_and_passes_creationflags_in_python() {
        let py_ok = crate::process::command("python3")
            .arg("--version")
            .output()
            .is_ok_and(|o| o.status.success());
        if !py_ok {
            return;
        }
        let rt = HookRuntime::default();
        let py_src = hermes_python_module(&rt);
        let harness = r#"
import json, subprocess, sys, types

src = sys.argv[1]
ns = {}
exec(compile(src, "hermes_aclp.py", "exec"), ns)

ns["HOOK_ARGV"] = [
    sys.executable,
    "-c",
    "import json, sys; print(json.dumps({'echo': json.loads(sys.stdin.read())}))",
]
res = ns["_fire"]("on_session_start", {"session_id": "s1"})
assert res == {"echo": {"session_id": "s1"}}, f"unexpected live result: {res!r}"

captured = {}
fake_subprocess = types.SimpleNamespace(CREATE_NO_WINDOW=0x08000000)

def fake_run(argv, **kwargs):
    captured["argv"] = argv
    captured["kwargs"] = kwargs
    return types.SimpleNamespace(stdout='{"ok": true}')

fake_subprocess.run = fake_run
ns["subprocess"] = fake_subprocess
res2 = ns["_fire"]("pre_llm_call", {"prompt": "hi"})
assert res2 == {"ok": True}, f"unexpected mock result: {res2!r}"
assert captured["kwargs"]["creationflags"] == 0x08000000, captured["kwargs"]
"#;
        let out = crate::process::command("python3")
            .arg("-c")
            .arg(harness)
            .arg(&py_src)
            .output()
            .unwrap_or_else(|e| panic!("failed to run python3: {e}"));
        assert!(
            out.status.success(),
            "python3 check failed:\nstdout: {}\nstderr: {}",
            String::from_utf8_lossy(&out.stdout),
            String::from_utf8_lossy(&out.stderr)
        );
    }
}
