#![cfg(unix)]

use std::fs;
use std::os::unix::fs::PermissionsExt as _;

use aclp_hooks::HookRuntime;
use aclp_hooks::adapters::plugins::opencode_plugin_file;

const SMOKE: &str = r#"import assert from "node:assert/strict";
import { existsSync, readFileSync } from "node:fs";
import plugin from "./aclp.mjs";

const hooks = {};
const hook = async (name, run) => { hooks[name] = run; };
const queue = [];
let wake = () => {};
const send = (type, data) => { queue.push({ type, data }); wake(); };
const subscribe = async function* ({ types, signal }) {
  signal.addEventListener("abort", () => wake());
  while (!signal.aborted) {
    const event = queue.shift();
    if (!event) await new Promise((resolve) => { wake = resolve; });
    else if (types.includes(event.type)) yield event;
  }
};
let messages;
const close = await plugin.setup({
  location: { directory: "/work/atlas" },
  session: { hook, context: async () => messages },
  tool: { hook },
  event: { subscribe },
});
const seen = () =>
  existsSync("calls") ? readFileSync("calls", "utf8").trim().split("\n").map((l) => JSON.parse(l)) : [];
const until = async (n) => {
  while (seen().length < n) await new Promise((resolve) => setTimeout(resolve, 5));
};

const sessionID = "ses_1";
await hooks.prompt({ sessionID, prompt: { text: "Which port?" } });
const systemOut = [];
await hooks.context({ sessionID, system: systemOut });
assert.equal(systemOut.length, 1);
assert.equal(systemOut[0].text, "Session boot.\n\nTurn recall.");
await hooks["execute.after"]({
  sessionID,
  id: "t1",
  tool: "shell",
  input: { command: "cat port" },
  status: "completed",
  result: { content: [{ type: "text", text: "4000" }] },
});
send("session.text.ended", { sessionID, text: "I will look." });
send("session.text.ended", { sessionID, text: "Port 4000." });
send("session.text.ended", { sessionID, text: " " });
send("session.text.ended", { sessionID: "ses_other", text: "Not ours." });
send("session.execution.succeeded", { sessionID: "ses_other" });
send("session.execution.succeeded", { sessionID });
await until(4);

await hooks.prompt({ sessionID, prompt: { text: "And the host?" } });
send("session.text.ended", { sessionID, text: "Half an ans" });
send("session.execution.interrupted", { sessionID });
send("session.compaction.started", { sessionID, reason: "auto" });
await until(6);
send("session.text.ended", { sessionID, text: "localhost" });
send("session.execution.succeeded", { sessionID });
await until(7);

messages = [
  { type: "user", text: "Hello?" },
  { type: "assistant", content: [{ type: "reasoning", text: "Hm." }, { type: "text", text: "Hello." }] },
];
await hooks["experimental.idle"]({ sessionID, background: [] });
await hooks["experimental.idle"]({ sessionID: "ses_other", background: [] });
send("session.text.ended", { sessionID, text: "Hello." });
send("session.execution.succeeded", { sessionID });
send("session.compaction.started", { sessionID, reason: "manual" });
await until(9);
await close();

const calls = seen();
assert.deepEqual(calls.map((c) => c.event), [
  "session.started",
  "prompt",
  "tool.after",
  "session.idle",
  "prompt",
  "session.compacting",
  "session.idle",
  "session.idle",
  "session.compacting",
  "session.deleted",
]);
assert.ok(calls.every((c) => c.payload.cwd === "/work/atlas" && c.payload.sessionID === sessionID));
assert.equal(calls[2].payload.output, "4000");
assert.equal(calls[3].payload.response, "Port 4000.");
assert.equal(calls[6].payload.response, "localhost");
assert.equal(calls[7].payload.response, "Hello.");
"#;

#[test]
fn the_opencode_plugin_sends_each_answer_once_with_the_folder_of_the_session() {
    let node = aclp_hooks::process::command("node")
        .arg("--version")
        .output();
    if !node.is_ok_and(|o| o.status.success()) {
        return;
    }
    let root = std::env::temp_dir().join(format!("aclp-opencode-{}", std::process::id()));
    fs::create_dir_all(&root).unwrap_or_else(|e| panic!("{e}"));
    let bin = root.join("hook");
    let script = "#!/bin/sh\nprintf '{\"event\":\"%s\",\"payload\":%s}\\n' \"$2\" \"$(cat)\" >> calls\ncase \"$2\" in\n  session.started) echo '{\"context\":\"Session boot.\"}' ;;\n  prompt) echo '{\"context\":\"Turn recall.\"}' ;;\n  *) echo '{}' ;;\nesac\n";
    fs::write(&bin, script).unwrap_or_else(|e| panic!("{e}"));
    fs::set_permissions(&bin, fs::Permissions::from_mode(0o755)).unwrap_or_else(|e| panic!("{e}"));
    let js = opencode_plugin_file(&HookRuntime::stable(bin.to_string_lossy(), "aclp-mcp"));
    fs::write(root.join("aclp.mjs"), js).unwrap_or_else(|e| panic!("{e}"));
    fs::write(root.join("smoke.mjs"), SMOKE).unwrap_or_else(|e| panic!("{e}"));
    let out = aclp_hooks::process::command("node")
        .arg("smoke.mjs")
        .current_dir(&root)
        .output()
        .unwrap_or_else(|e| panic!("{e}"));
    let _ = fs::remove_dir_all(&root);
    assert!(
        out.status.success(),
        "{}",
        String::from_utf8_lossy(&out.stderr)
    );
}
