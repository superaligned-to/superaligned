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
    const queueContext = (sessionID, text) => {
      if (!text) return;
      const prev = context.get(sessionID);
      context.set(sessionID, prev ? `${prev}\n\n${text}` : text);
    };
    const start = async (sessionID) => {
      if (started.has(sessionID)) return;
      started.add(sessionID);
      const reply = await invokeHook("session.started", { sessionID, cwd });
      queueContext(sessionID, reply?.context);
    };
    await ctx?.session?.hook?.("prompt", async (input) => {
      const sessionID = input?.sessionID;
      if (typeof sessionID !== "string" || sessionID === "") return;
      await start(sessionID);
      const reply = await invokeHook("prompt", { sessionID, text: input?.prompt?.text, cwd });
      if (reply?.blocked) throw new Error(`ACLP blocked this prompt: ${reply.blocked}`);
      queueContext(sessionID, reply?.context);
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
