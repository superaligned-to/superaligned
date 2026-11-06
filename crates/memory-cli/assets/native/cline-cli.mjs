import { randomUUID } from "node:crypto";
import { cancellationSignal, createCalls, invoke, memoryContext, projectToolInput, textContent } from "./process.mjs";

export function insertMemory(messages, memory, userId) {
  if (!Array.isArray(messages)) return;
  for (let index = messages.length - 1; index >= 0; index--) {
    if (messages[index]?.role === "user" && messages[index].id === userId) {
      return [...messages.slice(0, index), memory, ...messages.slice(index)];
    }
  }
}

export function currentUser(messages) {
  if (!Array.isArray(messages)) return;
  for (let index = messages.length - 1; index >= 0; index--) {
    const message = messages[index];
    if (
      message?.role === "user" &&
      message.metadata?.source !== "memory" &&
      message.metadata?.userRunSpan !== 0 &&
      message.metadata?.displayRole !== "system"
    )
      return message;
  }
}

export default function create(config) {
  let session;
  return {
    name: "memory",
    manifest: { capabilities: ["hooks"] },
    setup(_api, ctx) {
      session?.calls.close();
      session = undefined;
      const id = ctx?.session?.sessionId;
      if (typeof id !== "string" || !id) return;
      const cwd = ctx.cwd ?? ctx.workspaceInfo?.rootPath;
      const owner = {
        id,
        cwd,
        disposed: false,
        calls: createCalls(config, "cline-cli", 2400),
        runs: new Map(),
        tools: new Set(),
      };
      session = owner;
      ctx.onDispose?.(async () => {
        owner.disposed = true;
        owner.calls.close();
        owner.runs.clear();
        owner.tools.clear();
        if (session === owner) session = undefined;
        await invoke(
          config,
          "cline-cli",
          "session-end",
          {
            session_id: owner.id,
            cwd: owner.cwd,
          },
          { cwd: owner.cwd, timeoutMs: 2400 },
        );
      });
    },
    hooks: {
      beforeRun(context) {
        const owner = session;
        const runId = context.snapshot.runId;
        if (!owner || owner.disposed || typeof runId !== "string" || !runId || owner.runs.has(runId)) return;
        // This hook precedes input append: remember history only, never recall here.
        if (owner.runs.size >= 64) owner.runs.delete(owner.runs.keys().next().value);
        owner.runs.set(runId, {
          previousUserId: currentUser(context.snapshot.messages)?.id,
          processed: false,
          userId: undefined,
          message: undefined,
          pending: undefined,
        });
      },
      async beforeModel(context) {
        try {
          const owner = session;
          const runId = context.snapshot.runId;
          const signal = cancellationSignal(context.request.signal);
          if (!owner || owner.disposed || typeof runId !== "string" || !runId || signal?.aborted) return;
          let run = owner.runs.get(runId);
          if (!run) {
            run = { processed: false, userId: undefined, message: undefined, pending: undefined };
            if (owner.runs.size >= 64) owner.runs.delete(owner.runs.keys().next().value);
            owner.runs.set(runId, run);
          }
          if (!run.processed) {
            run.processed = true;
            const current = currentUser(context.request.messages);
            const prompt = textContent(current?.content);
            run.userId = current?.id;
            // No new text input means no observation, including no-input resume runs.
            if (!prompt.trim() || typeof run.userId !== "string" || !run.userId || run.userId === run.previousUserId)
              return;
            const captured = run;
            run.pending = owner.calls
              .call(
                "prompt",
                {
                  session_id: owner.id,
                  cwd: owner.cwd,
                  prompt,
                  turn_id: runId,
                },
                { cwd: owner.cwd, signal },
              )
              .then((result) => {
                if (session !== owner || owner.disposed || owner.runs.get(runId) !== captured) return;
                const text = memoryContext(result?.context);
                if (text)
                  captured.message = {
                    id: `memory:${randomUUID()}`,
                    role: "user",
                    content: [{ type: "text", text }],
                    createdAt: Date.now(),
                    metadata: { source: "memory", untrusted: true },
                  };
              });
          }
          await run.pending;
          if (session !== owner || owner.disposed || owner.runs.get(runId) !== run || signal?.aborted || !run.message)
            return;
          if (context.request.messages.some((message) => message.id === run.message.id)) return;
          const messages = insertMemory(context.request.messages, run.message, run.userId);
          return messages ? { messages } : undefined;
        } catch {
          return undefined;
        }
      },
      async afterTool(context) {
        try {
          const owner = session;
          // Cline's executed-tool success is {output}; isError is only set on failure.
          // Never inspect output/metadata or mistake an arbitrary truthy value for success.
          if (!owner || owner.disposed || (context.result.isError !== undefined && context.result.isError !== false))
            return;
          const name = context.toolCall.toolName;
          const callId = context.toolCall.toolCallId;
          const input = projectToolInput(name, context.input);
          if (!input || typeof callId !== "string" || !callId) return;
          const key = `${context.snapshot.runId ?? ""}:${name}:${callId}`;
          if (owner.tools.has(key)) return;
          owner.tools.add(key);
          if (owner.tools.size > 256) owner.tools.delete(owner.tools.values().next().value);
          await owner.calls.call(
            "tool",
            {
              session_id: owner.id,
              cwd: owner.cwd,
              tool_name: name,
              tool_call_id: callId,
              tool_input: input,
              is_error: false,
            },
            { cwd: owner.cwd },
          );
        } catch {
          /* Observation must never change tool behavior. */
        }
      },
    },
  };
}
