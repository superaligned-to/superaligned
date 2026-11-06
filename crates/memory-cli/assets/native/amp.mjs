import { createCalls, invoke, memoryContext } from "./process.mjs";

export default function create(config) {
  return function memory(amp) {
    const threads = new Map();
    let disposed = false;
    let cwd;
    try {
      if (amp.system.workspaceRoot) cwd = amp.helpers.filePathFromURI(amp.system.workspaceRoot);
    } catch {
      /* Workspace is optional; never guess a different session's cwd. */
    }

    const getThread = (id) => {
      if (disposed || typeof id !== "string" || !id) return;
      let state = threads.get(id);
      if (!state) {
        // Bounded retained state, without claiming eviction is a real thread end.
        if (threads.size >= 64) {
          const oldest = threads.keys().next().value;
          threads.get(oldest).calls.close();
          threads.delete(oldest);
        }
        state = { id, calls: createCalls(config, "amp", 12000), turn: undefined, tools: new Set() };
      }
      threads.delete(id);
      threads.set(id, state);
      return state;
    };
    const on = (name, handler) =>
      amp.on(name, async (event) => {
        try {
          return await handler(event);
        } catch {
          return undefined;
        }
      });

    on("agent.start", async (event) => {
      if (typeof event.message !== "string" || !event.message.trim() || typeof event.id !== "string" || !event.id)
        return;
      const state = getThread(event.thread?.id);
      if (!state) return;
      if (state.turn?.id !== event.id) {
        state.calls.cancel();
        const turn = { id: event.id, context: "", pending: undefined };
        state.turn = turn;
        turn.pending = state.calls
          .call(
            "prompt",
            {
              session_id: state.id,
              cwd,
              prompt: event.message,
              turn_id: event.id,
            },
            { cwd },
          )
          .then((result) => {
            if (!disposed && threads.get(state.id) === state && state.turn === turn) {
              turn.context = memoryContext(result?.context);
            }
          });
      }
      const turn = state.turn;
      await turn.pending;
      if (!disposed && threads.get(state.id) === state && state.turn === turn && turn.context) {
        return { message: { content: turn.context, display: false } };
      }
    });

    on("tool.result", async (event) => {
      if (
        event.status !== "done" ||
        typeof event.toolUseID !== "string" ||
        !event.toolUseID ||
        typeof event.tool !== "string" ||
        !event.tool
      )
        return;
      const files = amp.helpers.filesModifiedByToolCall(event);
      if (!Array.isArray(files) || !files.length || files.length > 32) return;
      const paths = files.map((file) => amp.helpers.filePathFromURI(file));
      if (
        !paths.every(
          (path) => typeof path === "string" && path.length > 0 && path.length <= 4096 && !path.includes("\0"),
        )
      )
        return;
      const state = getThread(event.thread?.id);
      const key = `${event.tool}:${event.toolUseID}`;
      if (!state || state.tools.has(key)) return;
      state.tools.add(key);
      if (state.tools.size > 256) state.tools.delete(state.tools.values().next().value);
      await state.calls.call(
        "tool",
        {
          session_id: state.id,
          cwd,
          tool_name: event.tool,
          tool_call_id: event.toolUseID,
          tool_input: { path: paths },
          is_error: false,
        },
        { cwd },
      );
    });

    // Amp has no session.end event. This is bounded graceful plugin cleanup only.
    amp.onDispose(async () => {
      disposed = true;
      const sessions = [...threads.values()];
      threads.clear();
      for (const state of sessions) state.calls.close();
      const deadline = Date.now() + 2400;
      let index = 0;
      const drain = async () => {
        while (index < sessions.length) {
          const timeoutMs = deadline - Date.now();
          if (timeoutMs < 100) return;
          const state = sessions[index++];
          await invoke(config, "amp", "session-end", { session_id: state.id, cwd }, { cwd, timeoutMs });
        }
      };
      try {
        await Promise.all(Array.from({ length: Math.min(4, sessions.length) }, drain));
      } catch {}
    });
  };
}
