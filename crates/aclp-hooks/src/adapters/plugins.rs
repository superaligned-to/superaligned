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
        "{prefix} {MANAGED}; reinstall with `npx aclp install {h}`.\nimport {{ {factory} }} from {module};\n\nexport default {factory}({arg});\n"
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
        "{header}\n{helper}\nexport default {{\n  id: \"aclp\",\n  \"experimental.session.compacting\": async (input) => {{\n    const sessionID = input?.sessionID;\n    if (typeof sessionID === \"string\" && sessionID !== \"\") {{\n      await invokeHook(\"session.compacting\", {{ sessionID, reason: input?.reason ?? input?.trigger }});\n    }}\n  }},\n  async setup(ctx) {{\n    const started = new Set();\n    const context = new Map();\n    const start = async (sessionID) => {{\n      if (started.has(sessionID)) return;\n      started.add(sessionID);\n      await invokeHook(\"session.started\", {{ sessionID }});\n    }};\n    await ctx?.session?.hook?.(\"prompt\", async (input) => {{\n      const sessionID = input?.sessionID;\n      if (typeof sessionID !== \"string\" || sessionID === \"\") return;\n      await start(sessionID);\n      const reply = await invokeHook(\"prompt\", {{ sessionID, text: input?.prompt?.text }});\n      if (reply?.blocked) throw new Error(`ACLP blocked this prompt: ${{reply.blocked}}`);\n      if (reply?.context) context.set(sessionID, reply.context);\n    }});\n    await ctx?.session?.hook?.(\"context\", async (input) => {{\n      const sessionID = input?.sessionID;\n      const text = typeof sessionID === \"string\" ? context.get(sessionID) : undefined;\n      if (!text || !Array.isArray(input?.system)) return;\n      context.delete(sessionID);\n      input.system.push({{ type: \"text\", text }});\n    }});\n    const onTool = (event) => async (input, output) => {{\n      const sessionID = input?.sessionID;\n      if (typeof sessionID !== \"string\" || sessionID === \"\") return;\n      await start(sessionID);\n      const reply = await invokeHook(event, {{\n        sessionID,\n        id: input?.id ?? input?.callID,\n        tool: input?.tool,\n        input: input?.input ?? input?.args,\n        status: input?.status ?? output?.status,\n        output: output?.output ?? input?.output,\n      }});\n      if (event === \"tool.before\" && reply?.blocked) throw new Error(`ACLP blocked this tool: ${{reply.blocked}}`);\n    }};\n    await ctx?.tool?.hook?.(\"execute.before\", onTool(\"tool.before\"));\n    await ctx?.tool?.hook?.(\"execute.after\", onTool(\"tool.after\"));\n  }},\n}};\n"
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
        "{header}\n{helper}\nexport default function aclpExtension(pi: any) {{\n  const pending = new Map<string, string>();\n  const sid = (ctx: any) => {{\n    const id = ctx?.sessionManager?.getSessionId?.();\n    return typeof id === \"string\" && id !== \"\" ? id : undefined;\n  }};\n  for (const name of [\"session_start\", \"tool_call\", \"tool_result\", \"session_before_compact\", \"message_end\", \"agent_end\", \"session_shutdown\"]) {{\n    pi?.on?.(name, async (event: any, ctx: any) => {{\n      const id = sid(ctx);\n      if (id) await invokeHook(name, {{ ...(event ?? {{}}), sessionId: id }});\n      return undefined;\n    }});\n  }}\n  pi?.on?.(\"input\", async (event: any, ctx: any) => {{\n    const id = sid(ctx);\n    if (!id) return undefined;\n    const reply: any = await invokeHook(\"input\", {{ ...(event ?? {{}}), sessionId: id }});\n    if (reply?.blocked) {{\n      ctx?.ui?.notify?.(`ACLP blocked this prompt: ${{reply.blocked}}`, \"error\");\n      return {{ handled: true }};\n    }}\n    if (reply?.context) pending.set(id, reply.context);\n    return undefined;\n  }});\n  pi?.on?.(\"before_agent_start\", async (_event: any, ctx: any) => {{\n    const id = sid(ctx);\n    const text = id ? pending.get(id) : undefined;\n    if (!id || !text) return undefined;\n    pending.delete(id);\n    return {{ message: {{ customType: \"aclp-context\", content: text, display: false }} }};\n  }});\n}}\n"
    )
}

#[must_use]
pub fn openclaw_plugin_file(runtime: &HookRuntime) -> String {
    if let Some(module) = &runtime.module {
        return ts_module_stub(module, "openclawPlugin", HarnessId::Openclaw);
    }
    let header = js_header(HarnessId::Openclaw);
    let helper = js_invoke_helper(runtime, HarnessId::Openclaw);
    format!(
        "{header}\n{helper}\nconst EVENTS = [\"session_start\", \"before_prompt_build\", \"before_tool_call\", \"after_tool_call\", \"before_compaction\", \"llm_output\", \"agent_end\", \"session_end\"];\n\nexport default {{\n  id: \"aclp\",\n  register(api) {{\n    for (const name of EVENTS) {{\n      api?.on?.(name, async (event, ctx) => {{\n        const sessionId = event?.sessionId ?? ctx?.sessionId ?? ctx?.sessionKey;\n        if (typeof sessionId !== \"string\" || sessionId === \"\") return undefined;\n        const reply = await invokeHook(name, {{ ...(event ?? {{}}), sessionId }});\n        if (name === \"before_prompt_build\" && reply?.context) {{\n          return {{ prependContext: reply.context }};\n        }}\n        return undefined;\n      }});\n    }}\n  }},\n}};\n"
    )
}

#[must_use]
pub fn amp_plugin_file(runtime: &HookRuntime) -> String {
    if let Some(module) = &runtime.module {
        return ts_module_stub(module, "ampPlugin", HarnessId::Amp);
    }
    let header = js_header(HarnessId::Amp);
    let helper = js_invoke_helper(runtime, HarnessId::Amp);
    format!(
        "{header}\n{helper}\nexport default function aclpAmp(amp: any) {{\n  const threads = new Set<string>();\n  const send = async (name: string, event: any) => {{\n    const threadId = event?.thread?.id;\n    if (typeof threadId !== \"string\" || threadId === \"\") return undefined;\n    threads.add(threadId);\n    const tool = event?.tool;\n    return invokeHook(name, {{\n      threadId,\n      message: event?.message,\n      tool: typeof tool === \"string\" ? tool : tool?.name,\n      toolUseID: event?.toolUseID ?? tool?.id,\n      input: event?.input ?? tool?.input,\n      output: event?.output,\n      status: event?.status,\n    }});\n  }};\n  for (const name of [\"session.start\", \"tool.call\", \"tool.result\", \"agent.end\"]) {{\n    amp?.on?.(name, async (event: any) => {{ await send(name, event); return undefined; }});\n  }}\n  amp?.on?.(\"agent.start\", async (event: any) => {{\n    const reply: any = await send(\"agent.start\", event);\n    if (!reply?.context) return undefined;\n    return {{ message: {{ content: reply.context, display: false }} }};\n  }});\n  amp?.onDispose?.(async () => {{\n    const ids = [...threads];\n    threads.clear();\n    await Promise.all(ids.map((threadId) => invokeHook(\"session.end\", {{ threadId }})));\n  }});\n}}\n"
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
        "{header}\n{helper}\nexport default {{\n  name: \"aclp\",\n  manifest: {{ capabilities: [\"hooks\"] }},\n  setup(_api: any, ctx: any) {{\n    const sessionId = ctx?.session?.sessionId;\n    if (typeof sessionId === \"string\" && sessionId !== \"\") {{\n      void invokeHook(\"session.start\", {{ sessionId }});\n      ctx?.onDispose?.(async () => {{ await invokeHook(\"session.end\", {{ sessionId }}); }});\n    }}\n    (this as any)._sessionId = sessionId;\n  }},\n  hooks: {{\n    async beforeModel(ctx: any) {{\n      const sessionId = ctx?.session?.sessionId;\n      const messages = ctx?.request?.messages;\n      if (!sessionId || !Array.isArray(messages)) return undefined;\n      for (let i = messages.length - 1; i >= 0; i--) {{\n        const m = messages[i];\n        if (m?.role === \"user\" && m?.metadata?.source !== \"aclp\") {{\n          const prompt = typeof m.content === \"string\" ? m.content : \"\";\n          if (!prompt.trim()) return undefined;\n          const reply: any = await invokeHook(\"prompt\", {{ sessionId, prompt }});\n          if (!reply?.context) return undefined;\n          const injected = {{ role: \"user\", content: [{{ type: \"text\", text: reply.context }}], metadata: {{ source: \"aclp\" }} }};\n          return {{ messages: [...messages.slice(0, i), injected, ...messages.slice(i)] }};\n        }}\n      }}\n      return undefined;\n    }},\n    async beforeTool(ctx: any) {{\n      await invokeHook(\"tool.before\", {{ sessionId: ctx?.session?.sessionId, toolName: ctx?.toolCall?.toolName, toolCallId: ctx?.toolCall?.toolCallId, input: ctx?.input }});\n    }},\n    async afterTool(ctx: any) {{\n      await invokeHook(\"tool.after\", {{ sessionId: ctx?.session?.sessionId, toolName: ctx?.toolCall?.toolName, toolCallId: ctx?.toolCall?.toolCallId, input: ctx?.input, isError: ctx?.result?.isError === true, output: ctx?.result?.output }});\n    }},\n    async afterRun(ctx: any) {{\n      await invokeHook(\"run.after\", {{ sessionId: ctx?.session?.sessionId, usage: ctx?.result?.usage }});\n    }},\n    async onEvent(event: any) {{\n      if ([\"context.compact\", \"compaction.started\", \"PreCompact\"].includes(event?.type)) {{\n        await invokeHook(\"context.compact\", {{ sessionId: event?.sessionId, reason: event?.reason ?? event?.trigger }});\n      }}\n    }},\n  }},\n}};\n"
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
        "# {MANAGED}; reinstall with `superaligned connect hermes`.\nimport json\nimport subprocess\n\nHOOK_ARGV = {argv}\nCLIENT_NAME = {client}\nVERSION = {ver}\n\n\ndef _fire(event, payload, timeout=10):\n    try:\n        done = subprocess.run(\n            [*HOOK_ARGV, \"hermes\", event],\n            input=json.dumps(payload, default=str),\n            capture_output=True,\n            text=True,\n            timeout=timeout,\n        )\n        return json.loads(done.stdout or \"{{}}\")\n    except Exception:\n        return {{}}\n\n\ndef _session(kwargs):\n    return kwargs.get(\"session_id\") or kwargs.get(\"task_id\") or \"\"\n\n\ndef _on_session_start(**kwargs):\n    _fire(\"on_session_start\", {{\"session_id\": _session(kwargs)}})\n\n\ndef _pre_llm_call(**kwargs):\n    reply = _fire(\"pre_llm_call\", {{\"session_id\": _session(kwargs), \"prompt\": kwargs.get(\"user_message\") or \"\"}}, 15)\n    if reply.get(\"blocked\"):\n        return {{\"action\": \"block\", \"message\": \"ACLP blocked this prompt: \" + str(reply[\"blocked\"])}}\n    if reply.get(\"context\"):\n        return {{\"context\": reply[\"context\"]}}\n    return None\n\n\ndef _pre_tool_call(**kwargs):\n    reply = _fire(\"pre_tool_call\", {{\"session_id\": _session(kwargs), \"tool_name\": kwargs.get(\"tool_name\"), \"tool_input\": kwargs.get(\"args\")}})\n    if reply.get(\"blocked\"):\n        return {{\"action\": \"block\", \"message\": \"ACLP blocked this tool: \" + str(reply[\"blocked\"])}}\n    return None\n\n\ndef _post_tool_call(**kwargs):\n    _fire(\"post_tool_call\", {{\"session_id\": _session(kwargs), \"tool_name\": kwargs.get(\"tool_name\"), \"tool_input\": kwargs.get(\"args\"), \"tool_response\": kwargs.get(\"result\")}})\n\n\ndef _post_llm_call(**kwargs):\n    _fire(\"post_llm_call\", {{\"session_id\": _session(kwargs)}})\n\n\ndef _subagent_start(**kwargs):\n    _fire(\"subagent_start\", {{\"session_id\": kwargs.get(\"parent_session_id\") or \"\", \"agent_id\": kwargs.get(\"child_subagent_id\") or kwargs.get(\"child_session_id\"), \"agent_type\": kwargs.get(\"child_role\")}})\n\n\ndef _subagent_stop(**kwargs):\n    _fire(\"subagent_stop\", {{\"session_id\": kwargs.get(\"parent_session_id\") or \"\", \"agent_id\": kwargs.get(\"child_session_id\"), \"agent_type\": kwargs.get(\"child_role\")}})\n\n\ndef _on_session_end(**kwargs):\n    _fire(\"on_session_end\", {{\"session_id\": _session(kwargs), \"reason\": \"interrupted\" if kwargs.get(\"interrupted\") else \"completed\"}})\n\n\ndef register(ctx):\n    ctx.register_hook(\"on_session_start\", _on_session_start)\n    ctx.register_hook(\"pre_llm_call\", _pre_llm_call)\n    ctx.register_hook(\"pre_tool_call\", _pre_tool_call)\n    ctx.register_hook(\"post_tool_call\", _post_tool_call)\n    ctx.register_hook(\"post_llm_call\", _post_llm_call)\n    ctx.register_hook(\"subagent_start\", _subagent_start)\n    ctx.register_hook(\"subagent_stop\", _subagent_stop)\n    ctx.register_hook(\"on_session_end\", _on_session_end)\n"
    )
}
