import assert from "node:assert/strict";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";

import create from "./opencode.mjs";

// Node receives the bridge's fixed first argument, "hook", as this script's filename.
const hookSource = `
const fs = require("node:fs");
let input = "";
process.stdin.on("data", (c) => (input += c));
process.stdin.on("end", () => {
  fs.appendFileSync("calls.jsonl", JSON.stringify({ argv: process.argv.slice(2), input: JSON.parse(input) }) + "\\n");
  process.stdout.write(JSON.stringify(process.argv[3] === "prompt" ? { context: "deploy with make ship" } : {}));
});
`;

function host(dir) {
  const hooks = new Map();
  const events = [];
  let wake;
  const ctx = {
    location: { directory: dir },
    session: { hook: async (name, fn) => hooks.set(`session.${name}`, fn) },
    tool: { hook: async (name, fn) => hooks.set(`tool.${name}`, fn) },
    event: {
      async *subscribe({ signal }) {
        signal.addEventListener("abort", () => wake?.());
        while (!signal.aborted) {
          if (events.length) yield events.shift();
          else await new Promise((resolve) => (wake = resolve));
        }
      },
    },
  };
  const emit = (event) => {
    events.push(event);
    wake?.();
  };
  return { ctx, hooks, emit };
}

async function calls(dir) {
  try {
    return (await readFile(join(dir, "calls.jsonl"), "utf8"))
      .split("\n")
      .filter(Boolean)
      .map((l) => JSON.parse(l));
  } catch {
    return [];
  }
}

async function until(fn) {
  for (let i = 0; i < 200; i++) {
    const val = await fn();
    if (val) return val;
    await new Promise((resolve) => setTimeout(resolve, 10));
  }
  return fn();
}

test("OpenCode recalls once per prompt, captures projected tools and ends deleted sessions", async (t) => {
  const dir = await mkdtemp(join(tmpdir(), "memory-native-opencode-"));
  t.after(() => rm(dir, { recursive: true, force: true }));
  await writeFile(join(dir, "hook"), hookSource);
  const { ctx, hooks, emit } = host(dir);
  const plugin = create({ bin: process.execPath });
  assert.equal(plugin.id, "memory");
  const dispose = await plugin.setup(ctx);

  await hooks.get("session.prompt")({ sessionID: "s1", messageID: "m1", prompt: { text: "how do we deploy?" } });
  const system = [];
  await hooks.get("session.context")({ sessionID: "s1", system });
  await hooks.get("session.context")({ sessionID: "s1", system });
  assert.equal(system.length, 1);
  assert.match(system[0].text, /<memory_json>\n"deploy with make ship"\n<\/memory_json>/u);

  const write = { sessionID: "s1", id: "c1", tool: "write", status: "completed" };
  await hooks.get("tool.execute.after")({ ...write, input: { filePath: "src/a.rs", content: "secret" } });
  await hooks.get("tool.execute.after")({ ...write, input: { filePath: "src/a.rs", content: "secret" } });
  emit({ type: "session.deleted.1", data: { sessionID: "s1" } });
  const seen = await until(async () => {
    const all = await calls(dir);
    return all.length === 3 && all;
  });
  await dispose();

  assert.deepEqual(
    seen.map((c) => c.argv.slice(0, 2)),
    [
      ["opencode", "prompt"],
      ["opencode", "tool"],
      ["opencode", "session-end"],
    ],
  );
  assert.deepEqual(seen[0].input, { session_id: "s1", cwd: dir, prompt: "how do we deploy?", turn_id: "m1" });
  assert.equal(seen[1].input.tool_call_id, "c1");
  assert.equal(seen[1].input.is_error, false);
  assert.doesNotMatch(JSON.stringify(seen[1].input.tool_input), /secret/u);
  assert.deepEqual(seen[2].input, { session_id: "s1", cwd: dir });
});
