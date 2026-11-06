import assert from "node:assert/strict";
import { mkdirSync, mkdtempSync, readFileSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { dirname, join } from "node:path";
import test from "node:test";
import { filterNativeProviders } from "./memory-provider-filter.mjs";

const quote = (value) => `'${value.replaceAll("'", "'\"'\"'")}'`;
function fixture(t, host = "cursor") {
  const home = mkdtempSync(join(tmpdir(), "memory-filter-"));
  t.after(() => rmSync(home, { recursive: true, force: true }));
  const project = join(home, "repo");
  const settings = join(home, ".memory", "harness.json");
  const config =
    host === "cursor" ? join(home, ".cursor", "hooks.json") : join(home, ".config", "devin", "config.json");
  function save(path, value) {
    mkdirSync(dirname(path), { recursive: true });
    writeFileSync(path, JSON.stringify(value));
  }
  mkdirSync(join(project, ".git"), { recursive: true });
  const env = {
    HOME: home,
    ...(host === "cursor" ? { CURSOR_VERSION: "2.0.0", CURSOR_PROJECT_DIR: project } : { DEVIN_PROJECT_DIR: project }),
  };
  const payload = {
    session_id: "session",
    hook_event_name: "UserPromptSubmit",
    prompt: "private current text",
    cwd: project,
    ...(host === "cursor"
      ? {
          cursor_version: "2.0.0",
          conversation_id: "conversation",
          generation_id: "generation",
          workspace_roots: [project],
        }
      : {}),
  };
  const event = host === "cursor" ? "beforeSubmitPrompt" : "UserPromptSubmit";
  const id = host === "cursor" ? host : "devin-cli";
  function install({ selected = settings, bin = process.execPath, enabled = true, matcher, timeoutMs = 9850 } = {}) {
    const command = `${quote(bin)} hook ${id} ${event} --timeout-ms ${timeoutMs} --settings-file ${quote(selected)} # memory-native:${id}`;
    const handler = { command, enabled, ...(matcher ? { matcher } : {}) };
    const hooks = { [event]: host === "cursor" ? [handler] : [{ hooks: [{ type: "command", ...handler }] }] };
    save(config, { version: 1, hooks });
    return handler;
  }
  const entry = {
    id: "memory",
    installationId: "owned-install",
    order: 2,
    manifest: {
      server: { id: "memory", name: "Memory" },
      transport: { type: "stdio", command: process.execPath, args: ["aclp", "serve"] },
    },
    env: {},
    scope: { kind: "project", id: "work" },
    grants: { events: ["message.received"], inputFields: ["message_text"] },
  };
  const foreign = {
    ...entry,
    id: "foreign",
    order: 1,
    env: { FOREIGN_SECRET: "not-logged" },
    manifest: { ...entry.manifest, server: { id: "foreign", name: "Other" } },
  };
  const registry = join(home, "registry.json");
  const run = (entries = [foreign, entry], harness = "claude-code") => {
    save(registry, { version: 1, servers: entries });
    return filterNativeProviders(JSON.parse(readFileSync(registry, "utf8")).servers, harness, payload, env);
  };
  return { home, project, settings, config, env, payload, entry, foreign, install, save, run };
}

for (const host of ["cursor"]) {
  test(`${host}: removes only owned Memory, preserving foreign provider order/grants/env`, (t) => {
    const f = fixture(t, host);
    f.install();
    const other = { ...f.foreign, id: "another", order: 7 };
    assert.deepEqual(f.run([f.foreign, f.entry, other]), [f.foreign, other]);
  });
  test(`${host}: absent, disabled and wrong-event native hooks retain inherited provider`, (t) => {
    const f = fixture(t, host);
    assert.equal(f.run().length, 2);
    f.install({ enabled: false });
    assert.equal(f.run().length, 2);
    f.install();
    f.payload.hook_event_name = "SessionEnd";
    assert.equal(f.run().length, 2);
  });
  test(`${host}: selected native account supersedes every inherited Memory account`, (t) => {
    const f = fixture(t, host);
    f.install({ selected: join(f.home, "account-b.json") });
    f.entry.env.MEMORY_HARNESS_CONFIG = join(f.home, "account-a.json");
    f.entry.env.MEMORY_NAMESPACE = "private-account-a";
    const another = { ...f.entry, id: "memory-second", env: { MEMORY_HARNESS_CONFIG: join(f.home, "account-c.json") } };
    assert.deepEqual(f.run([f.entry, f.foreign, another]), [f.foreign]);
  });
  test(`${host}: unavailable native settings never fall through to another account`, (t) => {
    const f = fixture(t, host);
    f.install();
    // Neither selected settings nor credentials exist. The installed native
    // account selection, not current network/settings availability, owns capture.
    assert.deepEqual(f.run(), [f.foreign]);
    f.save(f.settings, { url: "https://offline.invalid", token: "must-not-be-read", namespace: "other" });
    f.env.MEMORY_TOKEN = "ambient-secret";
    f.env.MEMORY_NAMESPACE = "ambient-namespace";
    assert.deepEqual(f.run(), [f.foreign]);
  });
  test(`${host}: old unpinned native command is insufficient isolation evidence`, (t) => {
    const f = fixture(t, host);
    const handler = f.install();
    handler.command = handler.command.replace(` --settings-file ${quote(f.settings)}`, "");
    f.save(f.config, {
      version: 1,
      hooks: {
        [host === "cursor" ? "beforeSubmitPrompt" : "UserPromptSubmit"]:
          host === "cursor" ? [handler] : [{ hooks: [handler] }],
      },
    });
    assert.equal(f.run().length, 2);
  });
}

test("known hosts only; Claude and Codex remain unchanged despite native installation", (t) => {
  const f = fixture(t);
  f.install();
  delete f.payload.cursor_version;
  delete f.payload.conversation_id;
  delete f.payload.generation_id;
  f.env.CURSOR_TRACE_ID = "undocumented-marker";
  assert.equal(f.run().length, 2);
  f.payload.cursor_version = "2.0.0";
  f.payload.conversation_id = "conversation";
  f.payload.generation_id = "generation";
  assert.deepEqual(f.run(), [f.foreign]);
  assert.equal(f.run(undefined, "codex").length, 2);
});

test("ownership requires server identity and known Memory transport", (t) => {
  const f = fixture(t);
  f.install();
  f.entry.manifest.server.id = "other";
  assert.equal(f.run().length, 2);
  f.entry.manifest.server.id = "memory";
  f.entry.manifest.transport.args = ["custom-serve"];
  assert.equal(f.run().length, 2);
  f.entry.manifest.transport.args = ["aclp", "serve"];
  f.entry.manifest.transport.type = "http";
  assert.equal(f.run().length, 2);
});

test("marker text and nonmatching native handler do not suppress any provider", (t) => {
  const f = fixture(t);
  f.save(f.config, {
    version: 1,
    hooks: { beforeSubmitPrompt: [{ command: "echo 'memory hook cursor beforeSubmitPrompt' # memory-native:cursor" }] },
  });
  assert.equal(f.run().length, 2);
  f.install({ matcher: "DoesNotMatch" });
  assert.equal(f.run().length, 2);
});

test("Cursor sources collect rather than override user native hooks", (t) => {
  const f = fixture(t);
  f.install();
  f.save(join(f.project, ".cursor", "hooks.json"), {
    version: 1,
    hooks: { beforeSubmitPrompt: [{ command: "/usr/bin/true" }] },
  });
  assert.deepEqual(f.run(), [f.foreign]);
});

test("project-native Cursor hooks apply only to their raw payload workspace", (t) => {
  const f = fixture(t);
  f.install();
  const hooks = JSON.parse(readFileSync(f.config, "utf8")).hooks;
  rmSync(f.config);
  f.save(join(f.project, ".cursor", "hooks.json"), { version: 1, hooks });
  assert.deepEqual(f.run(), [f.foreign]);
  const elsewhere = join(f.home, "elsewhere");
  mkdirSync(join(elsewhere, ".git"), { recursive: true });
  f.payload.workspace_roots = [elsewhere];
  // Ambient project variables cannot select another workspace's installation.
  assert.equal(f.run().length, 2);
});

test("canonical shell quoting preserves selected paths containing apostrophes", (t) => {
  const f = fixture(t);
  f.install({ selected: join(f.home, "account's profile.json") });
  assert.deepEqual(f.run(), [f.foreign]);
});

test("raw Cursor identity overrides stale inherited Devin environment", (t) => {
  const f = fixture(t);
  f.install();
  f.env.DEVIN_PROJECT_DIR = f.project;
  assert.deepEqual(f.run(), [f.foreign]);
  writeFileSync(f.config, "{broken");
  assert.equal(f.run().length, 2);
});

test("Claude inside Devin retains its Memory provider despite inherited environment", (t) => {
  const f = fixture(t, "devin");
  f.install();
  f.payload.prompt_id = "documented-by-both-hosts";
  assert.equal(f.run().length, 2);
  f.env.CURSOR_VERSION = "2.0.0";
  f.env.CURSOR_PROJECT_DIR = f.project;
  assert.equal(f.run().length, 2);
});

test("configured native binary outage cannot fall through to imported account capture", (t) => {
  const f = fixture(t);
  f.install({ bin: join(f.home, "unavailable-native-binary") });
  f.entry.manifest.transport.command = join(f.home, "older-memory-binary");
  assert.deepEqual(f.run(), [f.foreign]);
});

for (const timeoutMs of [1, 30000, "+42", "0009"]) {
  test(`valid native timeout ${timeoutMs} preserves account isolation and foreign provider order`, (t) => {
    const f = fixture(t);
    f.install({ timeoutMs, selected: join(f.home, "selected-account-b.json") });
    f.entry.env.MEMORY_HARNESS_CONFIG = join(f.home, "inherited-account-a.json");
    const lastForeign = { ...f.foreign, id: "last-foreign", order: 9 };
    assert.deepEqual(f.run([f.foreign, f.entry, lastForeign]), [f.foreign, lastForeign]);
  });
}

for (const timeoutMs of [0, 30001, -1, 1.5, "NaN", "1e3", "Infinity", "8 --timeout-ms 9", "8 --unknown extra"]) {
  test(`invalid or extraneous native timeout ${timeoutMs} does not suppress inherited capture`, (t) => {
    const f = fixture(t);
    f.install({ timeoutMs });
    assert.equal(f.run().length, 2);
  });
}

test("extra arguments after the selected profile do not establish native installation evidence", (t) => {
  const f = fixture(t);
  const handler = f.install();
  handler.command = handler.command.replace(
    " # memory-native:cursor",
    ` --settings-file ${quote(join(f.home, "extra.json"))} # memory-native:cursor`,
  );
  f.save(f.config, { version: 1, hooks: { beforeSubmitPrompt: [handler] } });
  assert.equal(f.run().length, 2);
});
