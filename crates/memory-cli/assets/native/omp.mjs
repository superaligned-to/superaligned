import { createHash, randomUUID } from "node:crypto";
import { createCalls, invoke, memoryContext, projectToolInput, textContent } from "./process.mjs";

function isHuman(message) {
  return message?.role === "user" && message.attribution === "user" && message.synthetic !== true;
}

// OMP context messages are deep copies; object identity is not a submission identity.
export function humanSubmission(messages) {
  if (!Array.isArray(messages)) return;
  let ordinal = 0;
  let latest;
  for (let index = 0; index < messages.length; index++) {
    const message = messages[index];
    if (!isHuman(message)) continue;
    ordinal++;
    const prompt = textContent(message.content);
    latest =
      prompt.trim() && Number.isFinite(message.timestamp)
        ? {
            index,
            prompt,
            message,
            key: createHash("sha256")
              .update(JSON.stringify([message.timestamp, ordinal, prompt]))
              .digest("hex"),
          }
        : undefined;
  }
  return latest;
}

export function withoutOwnedMemory(messages, marker) {
  if (!Array.isArray(messages) || typeof marker !== "string" || !marker) return messages;
  const owned = (message) =>
    message?.role === "user" &&
    message.attribution === "agent" &&
    message.synthetic === true &&
    typeof message.content === "string" &&
    message.content.startsWith(`${marker}\n`);
  return messages.some(owned) ? messages.filter((message) => !owned(message)) : messages;
}

function remember(set, key) {
  if (set.has(key)) return false;
  set.add(key);
  if (set.size > 256) set.delete(set.values().next().value);
  return true;
}

export default function create(config) {
  return function memory(pi) {
    let active;
    let stopped = false;
    const memoryMarker = `[memory-context:${randomUUID()}]`;

    const identity = (ctx) => {
      const id = ctx.sessionManager.getSessionId();
      return typeof id === "string" && id ? id : undefined;
    };
    const branch = (ctx) => ctx.sessionManager.getBranch();
    const makeState = (ctx, seedHistory) => ({
      id: identity(ctx),
      cwd: ctx.cwd,
      baseline: seedHistory ? branch(ctx).length : 0,
      calls: createCalls(config, "omp", 12000),
      seen: new Set(),
      tools: new Set(),
      snapshot: undefined,
    });
    const owns = (state, ctx) => !stopped && active === state && identity(ctx) === state.id;
    const ensure = (ctx) => {
      if (stopped) return;
      const id = identity(ctx);
      if (!id) return;
      if (active?.id !== id) {
        active?.calls.close();
        active = makeState(ctx, false);
      }
      return active;
    };
    const reset = (ctx) => {
      active?.calls.close();
      active = stopped ? undefined : makeState(ctx, true);
    };
    const end = async (ctx, shutdown = false) => {
      const state = active ?? (identity(ctx) ? makeState(ctx, true) : undefined);
      active = undefined;
      if (shutdown) stopped = true;
      state?.calls.close();
      if (state?.id)
        await invoke(
          config,
          "omp",
          "session-end",
          {
            session_id: state.id,
            cwd: state.cwd,
          },
          { timeoutMs: 1700, cwd: state.cwd },
        );
    };
    const afterNavigation = async (ctx) => {
      const previous = active;
      reset(ctx);
      // A fork may replace the session ID; tree navigation within one session does not end it.
      if (previous?.id && previous.id !== active?.id) {
        await invoke(
          config,
          "omp",
          "session-end",
          {
            session_id: previous.id,
            cwd: previous.cwd,
          },
          { timeoutMs: 1700, cwd: previous.cwd },
        );
      }
    };
    const on = (name, handler) =>
      pi.on(name, async (event, ctx) => {
        try {
          return await handler(event, ctx);
        } catch {
          return undefined;
        }
      });

    on("session_start", (_event, ctx) => reset(ctx));
    on("session_before_switch", (_event, ctx) => end(ctx));
    on("session_switch", (_event, ctx) => reset(ctx));
    // Branch/tree navigation invalidates both dedup state and pending recall ownership.
    on("session_before_branch", () => {
      active?.calls.cancel();
    });
    on("session_branch", (_event, ctx) => afterNavigation(ctx));
    on("session_before_tree", () => {
      active?.calls.cancel();
    });
    on("session_tree", (_event, ctx) => afterNavigation(ctx));
    on("session_shutdown", (_event, ctx) => end(ctx, true));

    on("context", async (event, ctx) => {
      const messages = withoutOwnedMemory(event.messages, memoryMarker);
      const cleaned = messages === event.messages ? undefined : { messages };
      const state = ensure(ctx);
      const selected = humanSubmission(messages);
      if (!state || !selected) return cleaned;
      let key = selected.key;
      const entries = branch(ctx);
      for (let index = entries.length - 1; index >= 0; index--) {
        const entry = entries[index];
        if (
          entry.type !== "message" ||
          !isHuman(entry.message) ||
          entry.message.timestamp !== selected.message.timestamp ||
          textContent(entry.message.content) !== selected.prompt
        )
          continue;
        if (index < state.baseline) return cleaned;
        key = entry.id;
        break;
      }
      if (state.snapshot?.key !== key) {
        if (!remember(state.seen, key)) return cleaned;
        state.calls.cancel();
        const snapshot = { key, context: "", pending: undefined };
        state.snapshot = snapshot;
        snapshot.pending = state.calls
          .call(
            "prompt",
            {
              session_id: state.id,
              cwd: state.cwd,
              prompt: selected.prompt,
              turn_id: key,
            },
            { cwd: state.cwd },
          )
          .then((result) => {
            if (owns(state, ctx) && state.snapshot === snapshot) snapshot.context = memoryContext(result?.context);
          });
      }
      const snapshot = state.snapshot;
      await snapshot.pending;
      if (!owns(state, ctx) || state.snapshot !== snapshot || !snapshot.context) return cleaned;
      const memory = {
        role: "user",
        attribution: "agent",
        synthetic: true,
        content: `${memoryMarker}\n${snapshot.context}`,
        timestamp: selected.message.timestamp,
      };
      return { messages: [...messages.slice(0, selected.index), memory, ...messages.slice(selected.index)] };
    });

    on("tool_result", async (event, ctx) => {
      if (event.isError !== false || typeof event.toolCallId !== "string") return;
      const input = projectToolInput(event.toolName, event.input);
      const state = ensure(ctx);
      if (!input || !state || !remember(state.tools, `${event.toolName}:${event.toolCallId}`)) return;
      await state.calls.call(
        "tool",
        {
          session_id: state.id,
          cwd: state.cwd,
          tool_name: event.toolName,
          tool_call_id: event.toolCallId,
          tool_input: input,
          is_error: false,
        },
        { cwd: state.cwd },
      );
    });
  };
}
