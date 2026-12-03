use crate::edits::MANAGED;
use crate::run::{CLIENT_NAME, VERSION};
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

#[must_use]
pub fn ts_module_stub(runtime_module: &str, factory: &str, harness: HarnessId) -> String {
    let prefix = concat!("/", "/");
    let h = harness.as_str();
    let arg = if factory == "piExtension" {
        json_str(h)
    } else {
        String::new()
    };
    let module = json_str(runtime_module);
    format!(
        "{prefix} {MANAGED}; reinstall with `superaligned connect {h}`.\nimport {{ {factory} }} from {module};\n\nexport default {factory}({arg});\n"
    )
}

fn js_invoke_helper(runtime: &HookRuntime, harness: HarnessId) -> String {
    let argv = json_argv(&runtime.hook_argv);
    let h = json_str(harness.as_str());
    format!(
        "import {{ execFile }} from \"node:child_process\";\n\nconst HOOK_ARGV = {argv};\nconst HARNESS = {h};\n\nfunction invokeHook(event, payload, timeoutMs = 15000) {{\n  return new Promise((resolve) => {{\n    const [cmd, ...baseArgs] = HOOK_ARGV;\n    if (!cmd) {{\n      resolve({{}});\n      return;\n    }}\n    const child = execFile(\n      cmd,\n      [...baseArgs, HARNESS, event],\n      {{ timeout: timeoutMs, maxBuffer: 4 * 1024 * 1024 }},\n      (_err, stdout) => {{\n        try {{\n          resolve(JSON.parse((stdout || \"\").trim() || \"{{}}\"));\n        }} catch {{\n          resolve({{}});\n        }}\n      }},\n    );\n    child.stdin?.end(JSON.stringify(payload ?? {{}}));\n  }});\n}}\n"
    )
}

#[must_use]
pub fn opencode_plugin_file(runtime: &HookRuntime) -> String {
    if let Some(module) = &runtime.module {
        return ts_module_stub(module, "opencodePlugin", HarnessId::Opencode);
    }
    let header = js_header(HarnessId::Opencode);
    let helper = js_invoke_helper(runtime, HarnessId::Opencode);
    format!(
        "{header}\n{helper}\nexport default {{\n  id: \"aclp\",\n  \"experimental.session.compacting\": async (input) => {{\n    const sessionID = input?.sessionID;\n    if (typeof sessionID === \"string\" && sessionID !== \"\") {{\n      await invokeHook(\"session.compacting\", {{ sessionID, reason: input?.reason ?? input?.trigger, cwd: input?.directory ?? process.cwd() }});\n    }}\n  }},\n  async setup(ctx) {{\n    const started = new Set();\n    const context = new Map();\n    const cwd = () => ctx?.directory ?? process.cwd();\n    const start = async (sessionID) => {{\n      if (started.has(sessionID)) return;\n      started.add(sessionID);\n      await invokeHook(\"session.started\", {{ sessionID, cwd: cwd() }});\n    }};\n    await ctx?.session?.hook?.(\"prompt\", async (input) => {{\n      const sessionID = input?.sessionID;\n      if (typeof sessionID !== \"string\" || sessionID === \"\") return;\n      await start(sessionID);\n      const reply = await invokeHook(\"prompt\", {{ sessionID, text: input?.prompt?.text, cwd: cwd() }});\n      if (reply?.blocked) throw new Error(`ACLP blocked this prompt: ${{reply.blocked}}`);\n      if (reply?.context) context.set(sessionID, reply.context);\n    }});\n    await ctx?.session?.hook?.(\"context\", async (input) => {{\n      const sessionID = input?.sessionID;\n      const text = typeof sessionID === \"string\" ? context.get(sessionID) : undefined;\n      if (!text || !Array.isArray(input?.system)) return;\n      context.delete(sessionID);\n      input.system.push({{ type: \"text\", text }});\n    }});\n    await ctx?.session?.hook?.(\"message.updated\", async (input) => {{\n      const sessionID = input?.sessionID ?? input?.info?.sessionID;\n      if (typeof sessionID !== \"string\" || sessionID === \"\") return;\n      await start(sessionID);\n      await invokeHook(\"message.updated\", {{\n        sessionID,\n        role: input?.role ?? input?.info?.role ?? input?.message?.role,\n        text: input?.text,\n        response: input?.response,\n        message: input?.message,\n        parts: input?.parts,\n        cwd: cwd(),\n      }});\n    }});\n    await ctx?.session?.hook?.(\"session.idle\", async (input) => {{\n      const sessionID = input?.sessionID;\n      if (typeof sessionID !== \"string\" || sessionID === \"\") return;\n      await invokeHook(\"session.idle\", {{\n        sessionID,\n        response: input?.response ?? input?.text,\n        messages: input?.messages,\n        cwd: cwd(),\n      }});\n    }});\n    await ctx?.session?.hook?.(\"session.deleted\", async (input) => {{\n      const sessionID = input?.sessionID;\n      if (typeof sessionID !== \"string\" || sessionID === \"\") return;\n      started.delete(sessionID);\n      context.delete(sessionID);\n      await invokeHook(\"session.deleted\", {{ sessionID, cwd: cwd() }});\n    }});\n    const onTool = (event) => async (input, output) => {{\n      const sessionID = input?.sessionID;\n      if (typeof sessionID !== \"string\" || sessionID === \"\") return;\n      await start(sessionID);\n      const reply = await invokeHook(event, {{\n        sessionID,\n        id: input?.id ?? input?.callID,\n        tool: input?.tool,\n        input: input?.input ?? input?.args,\n        status: input?.status ?? output?.status,\n        output: output?.output ?? input?.output,\n        cwd: cwd(),\n      }});\n      if (event === \"tool.before\" && reply?.blocked) throw new Error(`ACLP blocked this tool: ${{reply.blocked}}`);\n    }};\n    await ctx?.tool?.hook?.(\"execute.before\", onTool(\"tool.before\"));\n    await ctx?.tool?.hook?.(\"execute.after\", onTool(\"tool.after\"));\n    const cleanup = async () => {{\n      const ids = [...started];\n      started.clear();\n      context.clear();\n      await Promise.all(ids.map((sessionID) => invokeHook(\"session.deleted\", {{ sessionID, cwd: cwd() }})));\n    }};\n    ctx?.onDispose?.(cleanup);\n    return cleanup;\n  }},\n}};\n"
    )
}

#[must_use]
pub fn pi_extension_file(runtime: &HookRuntime, harness: HarnessId) -> String {
    if let Some(module) = &runtime.module {
        return ts_module_stub(module, "piExtension", harness);
    }
    let header = js_header(harness);
    let helper = js_invoke_helper(runtime, harness);
    format!(
        "{header}\n{helper}\nexport default function aclpExtension(pi: any) {{\n  const pending = new Map<string, string>();\n  const sid = (ctx: any) => {{\n    const id = ctx?.sessionManager?.getSessionId?.();\n    return typeof id === \"string\" && id !== \"\" ? id : undefined;\n  }};\n  const cwdOf = (ctx: any) => ctx?.cwd ?? process.cwd();\n  for (const name of [\"session_start\", \"tool_result\", \"session_before_compact\", \"message_end\", \"agent_end\", \"session_shutdown\"]) {{\n    pi?.on?.(name, async (event: any, ctx: any) => {{\n      const id = sid(ctx);\n      if (id) await invokeHook(name, {{ ...(event ?? {{}}), sessionId: id, cwd: cwdOf(ctx) }});\n      return undefined;\n    }});\n  }}\n  pi?.on?.(\"tool_call\", async (event: any, ctx: any) => {{\n    const id = sid(ctx);\n    if (!id) return undefined;\n    const reply: any = await invokeHook(\"tool_call\", {{ ...(event ?? {{}}), sessionId: id, cwd: cwdOf(ctx) }});\n    if (reply?.blocked) {{\n      return {{ block: true, reason: `ACLP blocked this tool: ${{reply.blocked}}` }};\n    }}\n    return undefined;\n  }});\n  pi?.on?.(\"input\", async (event: any, ctx: any) => {{\n    const id = sid(ctx);\n    if (!id) return undefined;\n    const reply: any = await invokeHook(\"input\", {{ ...(event ?? {{}}), sessionId: id, cwd: cwdOf(ctx) }});\n    if (reply?.blocked) {{\n      ctx?.ui?.notify?.(`ACLP blocked this prompt: ${{reply.blocked}}`, \"error\");\n      return {{ handled: true }};\n    }}\n    if (reply?.context) pending.set(id, reply.context);\n    return undefined;\n  }});\n  pi?.on?.(\"before_agent_start\", async (_event: any, ctx: any) => {{\n    const id = sid(ctx);\n    const text = id ? pending.get(id) : undefined;\n    if (!id || !text) return undefined;\n    pending.delete(id);\n    return {{ message: {{ customType: \"aclp-context\", content: text, display: false }} }};\n  }});\n}}\n"
    )
}

const OPENCLAW_PLUGIN_BODY: &str = r#"const EVENTS = [
  "session_start",
  "before_prompt_build",
  "before_tool_call",
  "after_tool_call",
  "before_compaction",
  "llm_output",
  "agent_end",
  "session_end",
];

function trimStr(value) {
  if (typeof value !== "string") return undefined;
  const text = value.trim();
  return text.length > 0 ? text : undefined;
}

function optionalInt(value) {
  return typeof value === "number" && Number.isInteger(value) ? value : undefined;
}

function optionalStringArray(value) {
  if (!Array.isArray(value)) return undefined;
  const out = [];
  for (const item of value) {
    const text = trimStr(item);
    if (text !== undefined) out.push(text);
  }
  return out;
}

function peerOf(source) {
  if (!source || typeof source !== "object") return undefined;
  if (typeof source.peer === "string") return trimStr(source.peer);
  if (source.peer && typeof source.peer === "object") {
    const nested = trimStr(source.peer.id);
    if (nested !== undefined) return nested;
  }
  return trimStr(source.peerId) ?? trimStr(source.groupId) ?? trimStr(source.conversationId);
}

function buildHookPayload(event, ctx) {
  const sessionId =
    trimStr(event?.sessionId) ??
    trimStr(ctx?.sessionId) ??
    trimStr(event?.sessionKey) ??
    trimStr(ctx?.sessionKey);
  if (sessionId === undefined) return undefined;
  const sessionKey = trimStr(event?.sessionKey) ?? trimStr(ctx?.sessionKey);
  const agentId = trimStr(event?.agentId) ?? trimStr(ctx?.agentId);
  const channel =
    trimStr(event?.channel) ??
    trimStr(ctx?.channel) ??
    trimStr(ctx?.channelId) ??
    trimStr(ctx?.messageProvider);
  const chatType = trimStr(event?.chatType) ?? trimStr(ctx?.chatType);
  const isGroup =
    typeof event?.isGroup === "boolean"
      ? event.isGroup
      : typeof ctx?.isGroup === "boolean"
        ? ctx.isGroup
        : undefined;
  const peer = peerOf(event) ?? peerOf(ctx);
  const workspaceDir = trimStr(event?.workspaceDir) ?? trimStr(ctx?.workspaceDir);
  const cwd = trimStr(event?.cwd) ?? trimStr(ctx?.cwd) ?? workspaceDir;
  const workspace = trimStr(event?.workspace) ?? trimStr(ctx?.workspace);
  const repo = trimStr(event?.repo) ?? trimStr(ctx?.repo);
  return {
    ...(event ?? {}),
    sessionId,
    ...(sessionKey === undefined ? {} : { sessionKey }),
    ...(agentId === undefined ? {} : { agentId }),
    ...(channel === undefined ? {} : { channel }),
    ...(chatType === undefined ? {} : { chatType }),
    ...(isGroup === undefined ? {} : { isGroup }),
    ...(peer === undefined ? {} : { peer }),
    ...(workspaceDir === undefined ? {} : { workspaceDir }),
    ...(cwd === undefined ? {} : { cwd }),
    ...(workspace === undefined ? {} : { workspace }),
    ...(repo === undefined ? {} : { repo }),
  };
}

export default {
  id: "aclp",
  register(api) {
    const cfg = api?.pluginConfig ?? api?.config ?? {};
    const apiBase = (
      trimStr(cfg.url) ??
      trimStr(process.env.SUPERALIGNED_URL) ??
      trimStr(process.env.BFM_URL) ??
      "http://127.0.0.1:8787"
    ).replace(/\/+$/, "");
    const apiToken =
      trimStr(cfg.token) ??
      trimStr(process.env.SUPERALIGNED_TOKEN) ??
      trimStr(process.env.BFM_TOKEN);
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
      trimStr(process.env.BFM_GRAPH) ??
      "default";

    function aclpHookUrl(base, name) {
      const normalized = base.replace(/\/+$/, "");
      const hookPath = normalized.endsWith("/hooks/openclaw")
        ? normalized
        : normalized.endsWith("/aclp")
          ? `${normalized}/hooks/openclaw`
          : `${normalized}/aclp/hooks/openclaw`;
      return `${hookPath}?event=${encodeURIComponent(name)}`;
    }

    async function postHook(name, payload, timeoutMs = 15000) {
      try {
        const headers = { "content-type": "application/json" };
        if (aclpToken !== undefined) headers.authorization = `Bearer ${aclpToken}`;
        const res = await fetch(aclpHookUrl(aclpBase, name), {
            method: "POST",
            headers,
            body: JSON.stringify(payload ?? {}),
            signal: AbortSignal.timeout(timeoutMs),
          },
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

    async function apiPost(path, body, timeoutMs = 15000) {
      const headers = { "content-type": "application/json" };
      if (apiToken !== undefined) headers.authorization = `Bearer ${apiToken}`;
      const res = await fetch(`${apiBase}${path}`, {
        method: "POST",
        headers,
        body: JSON.stringify(body),
        signal: AbortSignal.timeout(timeoutMs),
      });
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
        throw new Error(msg);
      }
      return parsed;
    }

    const tools = [
      {
        name: "superaligned_recall",
        description: "Recall token-budgeted memories from the Superaligned knowledge graph for a prompt.",
        promptGuidance:
          "Call before answering questions about past decisions, preferences, project conventions, or historical context.",
        inputSchema: {
          type: "object",
          additionalProperties: false,
          required: ["prompt"],
          properties: {
            prompt: { type: "string", minLength: 1 },
            graph: { type: "string", minLength: 1 },
            limit: { type: "integer", minimum: 1, maximum: 50 },
            workspace: { type: "string" },
            sessionKey: { type: "string" },
            abstain: { type: "boolean" },
          },
        },
        execute: async (args, ctx) => {
          const prompt = trimStr(args?.prompt);
          if (prompt === undefined) {
            throw new Error("superaligned_recall requires a non-empty prompt");
          }
          const graph = trimStr(args?.graph) ?? defaultGraph;
          const limit = optionalInt(args?.limit) ?? 8;
          const sessionKey =
            trimStr(args?.sessionKey) ?? trimStr(ctx?.sessionId) ?? trimStr(ctx?.sessionKey);
          const workspace = trimStr(args?.workspace) ?? trimStr(ctx?.workspace);
          return apiPost(`/v1/graphs/${encodeURIComponent(graph)}/recalls`, {
            prompt,
            limit,
            withMemories: true,
            ...(sessionKey === undefined ? {} : { sessionKey }),
            ...(workspace === undefined ? {} : { workspace }),
            ...(typeof args?.abstain === "boolean" ? { abstain: args.abstain } : {}),
          });
        },
      },
      {
        name: "superaligned_search",
        description: "Run BM25 lexical search over nodes in a Superaligned graph.",
        promptGuidance:
          "Use when looking up exact entity names, identifiers, error strings, or specific keywords in the graph.",
        inputSchema: {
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
        execute: async (args) => {
          const text = trimStr(args?.text);
          if (text === undefined) {
            throw new Error("superaligned_search requires a non-empty text query");
          }
          const graph = trimStr(args?.graph) ?? defaultGraph;
          const limit = optionalInt(args?.limit);
          const asOf = trimStr(args?.asOf);
          const revision = optionalInt(args?.revision);
          return apiPost(`/v1/graphs/${encodeURIComponent(graph)}/search/lexical`, {
            text,
            ...(limit === undefined ? {} : { limit }),
            ...(asOf === undefined ? {} : { as_of: asOf }),
            ...(revision === undefined ? {} : { revision }),
          });
        },
      },
      {
        name: "superaligned_traverse",
        description: "Walk edges from one or more seed node IDs in a Superaligned graph.",
        promptGuidance:
          "Use after recall or lexical search to inspect connected entities, decisions, and supporting or contradicting edges.",
        inputSchema: {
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
        execute: async (args) => {
          const seeds = optionalStringArray(args?.seeds);
          if (seeds === undefined || seeds.length === 0) {
            throw new Error("superaligned_traverse requires at least one seed node ID");
          }
          const graph = trimStr(args?.graph) ?? defaultGraph;
          const edgeTypes = optionalStringArray(args?.edgeTypes);
          const direction =
            args?.direction === "outgoing" ||
            args?.direction === "incoming" ||
            args?.direction === "both"
              ? args.direction
              : undefined;
          const maxHops = optionalInt(args?.maxHops);
          const maxNodes = optionalInt(args?.maxNodes);
          return apiPost(`/v1/graphs/${encodeURIComponent(graph)}/traverse`, {
            seeds,
            ...(edgeTypes === undefined ? {} : { edge_types: edgeTypes }),
            ...(direction === undefined ? {} : { direction }),
            ...(maxHops === undefined ? {} : { max_hops: maxHops }),
            ...(maxNodes === undefined ? {} : { max_nodes: maxNodes }),
          });
        },
      },
      {
        name: "superaligned_apply",
        description: "Apply an atomic batch of graph operations or write a durable memory fact to Superaligned.",
        promptGuidance:
          "Use to persist durable decisions, facts, preferences, commitments, or corrections. Search first and supersede or update instead of duplicating.",
        inputSchema: {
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
        execute: async (args, ctx) => {
          const graph = trimStr(args?.graph) ?? defaultGraph;
          const sessionKey =
            trimStr(args?.sessionKey) ?? trimStr(ctx?.sessionId) ?? trimStr(ctx?.sessionKey);
          const idempotencyKey = trimStr(args?.idempotencyKey);
          if (Array.isArray(args?.operations)) {
            const operations = args.operations.filter(
              (entry) => entry && typeof entry === "object" && !Array.isArray(entry),
            );
            if (operations.length === 0 || operations.length !== args.operations.length) {
              throw new Error("superaligned_apply operations must be a non-empty array of objects");
            }
            return apiPost(`/v1/graphs/${encodeURIComponent(graph)}/apply`, {
              operations,
              ...(sessionKey === undefined ? {} : { session_key: sessionKey }),
              ...(idempotencyKey === undefined ? {} : { idempotency_key: idempotencyKey }),
            });
          }
          const content = trimStr(args?.content);
          if (content === undefined) {
            throw new Error("superaligned_apply requires either operations or content");
          }
          const category = trimStr(args?.category) ?? "fact";
          const workspace = trimStr(args?.workspace) ?? trimStr(ctx?.workspace);
          const entityRef = trimStr(args?.entityRef);
          const op = {
            op: "write",
            content,
            category,
            ...(sessionKey === undefined ? {} : { session_key: sessionKey }),
            ...(workspace === undefined ? {} : { workspace }),
            ...(entityRef === undefined ? {} : { entity_ref: entityRef }),
          };
          return apiPost(`/v1/graphs/${encodeURIComponent(graph)}/apply`, {
            operations: [op],
            ...(sessionKey === undefined ? {} : { session_key: sessionKey }),
            ...(idempotencyKey === undefined ? {} : { idempotency_key: idempotencyKey }),
          });
        },
      },
    ];

    for (const tool of tools) {
      api.registerTool(tool);
    }
  },
};
"#;

#[must_use]
pub fn openclaw_plugin_file(runtime: &HookRuntime) -> String {
    if let Some(module) = &runtime.module {
        return ts_module_stub(module, "openclawPlugin", HarnessId::Openclaw);
    }
    let header = js_header(HarnessId::Openclaw);
    let helper = js_invoke_helper(runtime, HarnessId::Openclaw);
    format!("{header}\n{helper}\n{OPENCLAW_PLUGIN_BODY}")
}

#[must_use]
pub fn amp_plugin_file(runtime: &HookRuntime) -> String {
    if let Some(module) = &runtime.module {
        return ts_module_stub(module, "ampPlugin", HarnessId::Amp);
    }
    let header = js_header(HarnessId::Amp);
    let helper = js_invoke_helper(runtime, HarnessId::Amp);
    format!(
        "{header}\n{helper}\nexport default function aclpAmp(amp: any) {{\n  const threads = new Set<string>();\n  const send = async (name: string, event: any) => {{\n    const threadId = event?.thread?.id;\n    if (typeof threadId !== \"string\" || threadId === \"\") return undefined;\n    threads.add(threadId);\n    const tool = event?.tool;\n    return invokeHook(name, {{\n      threadId,\n      message: event?.message,\n      response: event?.response,\n      text: event?.text,\n      messages: event?.messages,\n      tool: typeof tool === \"string\" ? tool : tool?.name,\n      toolUseID: event?.toolUseID ?? tool?.id,\n      input: event?.input ?? tool?.input,\n      output: event?.output,\n      status: event?.status,\n      cwd: event?.cwd ?? process.cwd(),\n    }});\n  }};\n  for (const name of [\"session.start\", \"tool.result\", \"agent.end\"]) {{\n    amp?.on?.(name, async (event: any) => {{ await send(name, event); return undefined; }});\n  }}\n  amp?.on?.(\"tool.call\", async (event: any) => {{\n    const reply: any = await send(\"tool.call\", event);\n    if (reply?.blocked) {{\n      return {{ action: \"reject-and-continue\", message: `ACLP blocked this tool: ${{reply.blocked}}` }};\n    }}\n    return undefined;\n  }});\n  amp?.on?.(\"agent.start\", async (event: any) => {{\n    const reply: any = await send(\"agent.start\", event);\n    if (reply?.blocked) {{\n      return {{ action: \"block\", message: `ACLP blocked this prompt: ${{reply.blocked}}` }};\n    }}\n    if (!reply?.context) return undefined;\n    return {{ message: {{ content: reply.context, display: false }} }};\n  }});\n  amp?.onDispose?.(async () => {{\n    const ids = [...threads];\n    threads.clear();\n    await Promise.all(ids.map((threadId) => invokeHook(\"session.end\", {{ threadId, cwd: process.cwd() }})));\n  }});\n}}\n"
    )
}

#[must_use]
pub fn cline_plugin_file(runtime: &HookRuntime) -> String {
    if let Some(module) = &runtime.module {
        return ts_module_stub(module, "clinePlugin", HarnessId::ClineCli);
    }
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
    let client = json_str(CLIENT_NAME);
    let ver = json_str(VERSION);
    format!(
        "# {MANAGED}; reinstall with `superaligned connect hermes`.\nimport json\nimport os\nimport subprocess\n\nHOOK_ARGV = {argv}\nCLIENT_NAME = {client}\nVERSION = {ver}\n\n\ndef _fire(event, payload, timeout=10):\n    try:\n        done = subprocess.run(\n            [*HOOK_ARGV, \"hermes\", event],\n            input=json.dumps(payload, default=str),\n            capture_output=True,\n            text=True,\n            timeout=timeout,\n        )\n        return json.loads(done.stdout or \"{{}}\")\n    except Exception:\n        return {{}}\n\n\ndef _session(kwargs):\n    return kwargs.get(\"session_id\") or kwargs.get(\"task_id\") or \"\"\n\n\ndef _cwd(kwargs):\n    val = kwargs.get(\"cwd\") or kwargs.get(\"working_directory\")\n    return val if isinstance(val, str) and val.strip() else os.getcwd()\n\n\ndef _extract_prompt(kwargs):\n    for key in (\"user_message\", \"prompt\"):\n        val = kwargs.get(key)\n        if isinstance(val, str) and val.strip():\n            return val\n    messages = kwargs.get(\"messages\")\n    if isinstance(messages, list):\n        for msg in reversed(messages):\n            if not isinstance(msg, dict) or msg.get(\"role\") != \"user\":\n                continue\n            content = msg.get(\"content\")\n            if isinstance(content, str) and content.strip():\n                return content\n            if isinstance(content, list):\n                parts = [\n                    b.get(\"text\", \"\")\n                    for b in content\n                    if isinstance(b, dict)\n                    and b.get(\"type\") in (\"text\", \"input_text\")\n                    and isinstance(b.get(\"text\"), str)\n                    and b.get(\"text\").strip()\n                ]\n                if parts:\n                    return \"\\n\".join(parts)\n            text = msg.get(\"text\")\n            if isinstance(text, str) and text.strip():\n                return text\n    return \"\"\n\n\ndef _on_session_start(**kwargs):\n    _fire(\"on_session_start\", {{\"session_id\": _session(kwargs), \"cwd\": _cwd(kwargs)}})\n\n\ndef _pre_llm_call(**kwargs):\n    reply = _fire(\"pre_llm_call\", {{\"session_id\": _session(kwargs), \"prompt\": _extract_prompt(kwargs), \"cwd\": _cwd(kwargs)}}, 15)\n    if reply.get(\"blocked\"):\n        return {{\"action\": \"block\", \"message\": \"ACLP blocked this prompt: \" + str(reply[\"blocked\"])}}\n    if reply.get(\"context\"):\n        return {{\"context\": reply[\"context\"]}}\n    return None\n\n\ndef _pre_tool_call(**kwargs):\n    reply = _fire(\"pre_tool_call\", {{\"session_id\": _session(kwargs), \"tool_name\": kwargs.get(\"tool_name\"), \"tool_input\": kwargs.get(\"args\"), \"cwd\": _cwd(kwargs)}})\n    if reply.get(\"blocked\"):\n        return {{\"action\": \"block\", \"message\": \"ACLP blocked this tool: \" + str(reply[\"blocked\"])}}\n    return None\n\n\ndef _post_tool_call(**kwargs):\n    _fire(\"post_tool_call\", {{\"session_id\": _session(kwargs), \"tool_name\": kwargs.get(\"tool_name\"), \"tool_input\": kwargs.get(\"args\"), \"tool_response\": kwargs.get(\"result\"), \"cwd\": _cwd(kwargs)}})\n\n\ndef _post_llm_call(**kwargs):\n    payload = {{\"session_id\": _session(kwargs), \"cwd\": _cwd(kwargs)}}\n    for key in (\"response\", \"assistant_message\", \"text\", \"messages\", \"output\"):\n        val = kwargs.get(key)\n        if val is not None:\n            payload[key] = val\n    _fire(\"post_llm_call\", payload)\n\n\ndef _subagent_start(**kwargs):\n    _fire(\"subagent_start\", {{\"session_id\": kwargs.get(\"parent_session_id\") or \"\", \"agent_id\": kwargs.get(\"child_subagent_id\") or kwargs.get(\"child_session_id\"), \"agent_type\": kwargs.get(\"child_role\")}})\n\n\ndef _subagent_stop(**kwargs):\n    _fire(\"subagent_stop\", {{\"session_id\": kwargs.get(\"parent_session_id\") or \"\", \"agent_id\": kwargs.get(\"child_session_id\"), \"agent_type\": kwargs.get(\"child_role\")}})\n\n\ndef _on_session_end(**kwargs):\n    _fire(\"on_session_end\", {{\"session_id\": _session(kwargs), \"reason\": \"interrupted\" if kwargs.get(\"interrupted\") else \"completed\", \"cwd\": _cwd(kwargs)}})\n\n\ndef register(ctx):\n    ctx.register_hook(\"on_session_start\", _on_session_start)\n    ctx.register_hook(\"pre_llm_call\", _pre_llm_call)\n    ctx.register_hook(\"pre_tool_call\", _pre_tool_call)\n    ctx.register_hook(\"post_tool_call\", _post_tool_call)\n    ctx.register_hook(\"post_llm_call\", _post_llm_call)\n    ctx.register_hook(\"subagent_start\", _subagent_start)\n    ctx.register_hook(\"subagent_stop\", _subagent_stop)\n    ctx.register_hook(\"on_session_end\", _on_session_end)\n"
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn ts_module_stub_points_reinstall_to_superaligned_connect() {
        let opencode = ts_module_stub(
            "file:///opt/aclp/dist/runtime.js",
            "opencodePlugin",
            HarnessId::Opencode,
        );
        assert!(opencode.contains("reinstall with `superaligned connect opencode`."));
        assert!(!opencode.contains("npx aclp install"));
        assert!(opencode.contains("export default opencodePlugin();"));

        let pi = ts_module_stub(
            "file:///opt/aclp/dist/runtime.js",
            "piExtension",
            HarnessId::Pi,
        );
        assert!(pi.contains("reinstall with `superaligned connect pi`."));
        assert!(pi.contains("export default piExtension(\"pi\");"));
    }
}
