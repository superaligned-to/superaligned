import { createCalls, invoke, memoryContext, projectToolInput } from "./process.mjs";

const str = (value) => (typeof value === "string" && value.length > 0 ? value : undefined);

const field = (value, key) =>
  value && typeof value === "object" && key in value ? Object.getOwnPropertyDescriptor(value, key)?.value : undefined;

function eventSession(raw) {
  return (
    str(field(field(raw, "data"), "sessionID")) ??
    str(field(field(raw, "properties"), "sessionID")) ??
    str(field(raw, "sessionID"))
  );
}

const quiet = (handler) => async (input) => {
  try {
    await handler(input);
  } catch {
    /* A memory failure never fails the host's turn. */
  }
};

export default function create(config) {
  async function setup(ctx) {
    const dir = str(field(ctx?.location, "directory"));
    const cwd = dir?.startsWith("/") ? dir : process.cwd();
    const sessions = new Map();
    const stop = new AbortController();

    const session = (id) => {
      let state = sessions.get(id);
      if (!state) {
        // Bounded retained state, without claiming eviction is a real session end.
        if (sessions.size >= 64) {
          const oldest = sessions.keys().next().value;
          sessions.get(oldest).calls.close();
          sessions.delete(oldest);
        }
        state = { calls: createCalls(config, "opencode", 12000), prompt: undefined, tools: new Set() };
        sessions.set(id, state);
      }
      return state;
    };

    await ctx.session.hook(
      "prompt",
      quiet(async (input) => {
        const id = str(input?.sessionID);
        const text = str(field(input?.prompt, "text"));
        if (!id || !text) return;
        session(id).prompt = { text, turn: str(input.messageID) };
      }),
    );

    // Recall once per submitted prompt, when OpenCode assembles the first model request.
    await ctx.session.hook(
      "context",
      quiet(async (input) => {
        const id = str(input?.sessionID);
        const system = input?.system;
        const state = id ? sessions.get(id) : undefined;
        const prompt = state?.prompt;
        if (!prompt || !Array.isArray(system)) return;
        state.prompt = undefined;
        const payload = { session_id: id, cwd, prompt: prompt.text };
        if (prompt.turn) payload.turn_id = prompt.turn;
        const result = await state.calls.call("prompt", payload, { cwd });
        const text = memoryContext(result?.context);
        if (text) system.push({ type: "text", text });
      }),
    );

    await ctx.tool.hook(
      "execute.after",
      quiet(async (input) => {
        const id = str(input?.sessionID);
        const call = str(input?.id);
        const tool = str(input?.tool);
        if (!id || !call || !tool) return;
        const projected = projectToolInput(tool, input.input);
        if (!projected) return;
        const state = session(id);
        if (state.tools.has(call)) return;
        state.tools.add(call);
        if (state.tools.size > 256) state.tools.delete(state.tools.values().next().value);
        await state.calls.call(
          "tool",
          {
            session_id: id,
            cwd,
            tool_name: tool,
            tool_call_id: call,
            tool_input: projected,
            is_error: input.status !== "completed",
          },
          { cwd },
        );
      }),
    );

    const stream = (async () => {
      for await (const raw of ctx.event.subscribe({ signal: stop.signal })) {
        if ((str(field(raw, "type")) ?? "").replace(/\.\d+$/, "") !== "session.deleted") continue;
        const id = eventSession(raw);
        const state = id ? sessions.get(id) : undefined;
        if (!state) continue;
        sessions.delete(id);
        state.calls.close();
        await invoke(config, "opencode", "session-end", { session_id: id, cwd }, { cwd, timeoutMs: 2400 });
      }
    })().catch(() => {});

    return async () => {
      stop.abort();
      for (const state of sessions.values()) state.calls.close();
      sessions.clear();
      await stream;
    };
  }

  return { id: "memory", setup };
}
