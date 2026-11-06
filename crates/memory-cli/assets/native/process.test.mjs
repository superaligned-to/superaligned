import assert from "node:assert/strict";
import { mkdtemp, readFile, rm, writeFile } from "node:fs/promises";
import { tmpdir } from "node:os";
import { join } from "node:path";
import { test } from "node:test";
import { setTimeout as delay } from "node:timers/promises";

import { createCalls, invoke } from "./process.mjs";

// Node receives the bridge's fixed first argument, "hook", as this script's
// filename. This is a private trusted executable fixture, not a mocked spawn.
const fixtureSource = `
const fs = require("node:fs");
const { spawn } = require("node:child_process");
const mode = fs.readFileSync("mode", "utf8");
fs.writeFileSync("pid", String(process.pid));
process.stdin.resume();
process.stdin.once("end", () => {
  const result = bytes => JSON.stringify({ context: "x".repeat(bytes - 14) });
  const run = () => {
    fs.writeFileSync("ready", "ready");
    if (mode === "stdout-limit") { process.stdout.write(result(65536)); return; }
    if (mode === "stdout-overflow") process.stdout.write(JSON.stringify({ context: "é".repeat(32762) }));
    if (mode === "stderr-limit") {
      process.stderr.write("e".repeat(8192));
      process.stdout.write(JSON.stringify({ context: "bounded diagnostics" }));
      return;
    }
    if (mode === "stderr-overflow") process.stderr.write("é".repeat(4097));
    if (mode === "nonzero") {
      process.stdout.write(JSON.stringify({ context: "must not be accepted" }));
      process.exitCode = 7;
      return;
    }
    setInterval(() => {}, 1000);
  };
  if (["hang", "stdout-overflow", "stderr-overflow"].includes(mode)) {
    const source = 'const fs = require("node:fs"); const beat = () => fs.appendFileSync("heartbeat", "."); beat(); process.stdout.write("ready"); setInterval(beat, 20);';
    const descendant = spawn(process.execPath, ["-e", source], { stdio: ["ignore", "pipe", "ignore"] });
    descendant.stdout.once("data", run);
    descendant.on("error", () => process.exit(8));
  } else run();
});
`;

async function within(promise, milliseconds, message) {
  let timer;
  try {
    return await Promise.race([
      promise,
      new Promise((_, reject) => {
        timer = setTimeout(() => reject(new Error(message)), milliseconds);
      }),
    ]);
  } finally {
    clearTimeout(timer);
  }
}

async function fixture(t, mode) {
  const cwd = await mkdtemp(join(tmpdir(), "memory-native-process-"));
  t.after(async () => {
    // Only this fixture's dedicated group may be killed. Never enumerate or
    // terminate ambient Memory/provider processes or touch a user directory.
    try {
      const pid = Number(await readFile(join(cwd, "pid"), "utf8"));
      if (Number.isSafeInteger(pid) && pid > 1) {
        try {
          process.kill(-pid, "SIGKILL");
        } catch (error) {
          if (error.code !== "ESRCH") throw error;
        }
      }
    } catch (error) {
      if (error.code !== "ENOENT") throw error;
    } finally {
      await rm(cwd, { recursive: true, force: true });
    }
  });
  await writeFile(join(cwd, "hook"), fixtureSource);
  await writeFile(join(cwd, "mode"), mode);
  return { cwd, config: { bin: process.execPath } };
}

async function waitForReady(cwd) {
  const deadline = performance.now() + 8000;
  while (performance.now() < deadline) {
    try {
      await readFile(join(cwd, "ready"));
      return;
    } catch (error) {
      if (error.code !== "ENOENT") throw error;
      await delay(10);
    }
  }
  assert.fail("fixture never became ready");
}

async function assertGroupStopped(cwd) {
  const pid = Number(await readFile(join(cwd, "pid"), "utf8"));
  const deadline = performance.now() + 2000;
  let running = true;
  while (running && performance.now() < deadline) {
    try {
      process.kill(pid, 0);
    } catch (error) {
      if (error.code === "ESRCH") running = false;
      else throw error;
    }
    if (running) await delay(10);
  }
  assert.equal(running, false, "native hook parent remained alive");
  // A killed descendant can be briefly visible as a zombie on some systems.
  // Its independent disk heartbeat must stop, regardless of reaper timing.
  await delay(100);
  const stopped = await readFile(join(cwd, "heartbeat"), "utf8");
  assert.ok(stopped.length > 0, "descendant actually ran before termination");
  await delay(150);
  assert.equal(await readFile(join(cwd, "heartbeat"), "utf8"), stopped, "provider descendant outlived its native hook");
}

const posixOnly = { skip: process.platform === "win32", timeout: 30000 };

// Windows is not a supported native installation platform; these assertions
// specifically exercise POSIX group termination, not merely child.kill().
test("native invocation deadline terminates its provider process group", posixOnly, async (t) => {
  const { config, cwd } = await fixture(t, "hang");
  const pending = invoke(config, "omp", "prompt", { session_id: "deadline" }, { cwd, timeoutMs: 2500 });
  await waitForReady(cwd);
  assert.equal(await within(pending, 5000, "native deadline failed to settle"), undefined);
  await assertGroupStopped(cwd);
});

test("native invocation cancellation terminates an already running provider group", posixOnly, async (t) => {
  const { config, cwd } = await fixture(t, "hang");
  const controller = new AbortController();
  const pending = invoke(
    config,
    "omp",
    "prompt",
    { session_id: "cancel" },
    {
      cwd,
      timeoutMs: 10000,
      signal: controller.signal,
    },
  );
  await waitForReady(cwd);
  controller.abort();
  assert.equal(await within(pending, 2000, "cancellation waited for the outer deadline"), undefined);
  await assertGroupStopped(cwd);
});

for (const stream of ["stdout", "stderr"]) {
  test(`native ${stream} byte overflow terminates the provider group before its deadline`, posixOnly, async (t) => {
    const { config, cwd } = await fixture(t, `${stream}-overflow`);
    const pending = invoke(config, "omp", "prompt", { session_id: `${stream}-overflow` }, { cwd, timeoutMs: 10000 });
    await waitForReady(cwd);
    assert.equal(await within(pending, 2000, `${stream} overflow did not settle promptly`), undefined);
    await assertGroupStopped(cwd);
  });
}

test("native stdout accepts a complete JSON response at the exact byte limit", { timeout: 15000 }, async (t) => {
  const { config, cwd } = await fixture(t, "stdout-limit");
  const result = await invoke(config, "omp", "prompt", { session_id: "stdout-limit" }, { cwd, timeoutMs: 10000 });
  assert.equal(result?.context.length, 65536 - 14);
});

test("native stderr accepts bounded diagnostics without contaminating the context response", {
  timeout: 15000,
}, async (t) => {
  const { config, cwd } = await fixture(t, "stderr-limit");
  assert.deepEqual(await invoke(config, "omp", "prompt", { session_id: "stderr-limit" }, { cwd, timeoutMs: 10000 }), {
    context: "bounded diagnostics",
  });
});

test("a failing native process cannot return apparently successful context JSON", { timeout: 15000 }, async (t) => {
  const { config, cwd } = await fixture(t, "nonzero");
  assert.equal(await invoke(config, "omp", "prompt", { session_id: "nonzero" }, { cwd, timeoutMs: 10000 }), undefined);
});

test("oversized UTF-8 input is rejected before a native process starts", { timeout: 15000 }, async (t) => {
  const { config, cwd } = await fixture(t, "nonzero");
  assert.equal(
    await invoke(
      config,
      "omp",
      "prompt",
      {
        session_id: "oversized",
        prompt: "é".repeat(131073),
      },
      { cwd, timeoutMs: 10000 },
    ),
    undefined,
  );
  await assert.rejects(readFile(join(cwd, "pid")), { code: "ENOENT" });
});

test("closing one native session cancels only its owned process group", posixOnly, async (t) => {
  const first = await fixture(t, "hang");
  const second = await fixture(t, "hang");
  const ownerA = createCalls(first.config, "omp", 10000);
  const ownerB = createCalls(second.config, "omp", 10000);
  t.after(() => {
    ownerA.close();
    ownerB.close();
  });
  const pendingA = ownerA.call("prompt", { session_id: "first" }, { cwd: first.cwd });
  const pendingB = ownerB.call("prompt", { session_id: "second" }, { cwd: second.cwd });
  await Promise.all([waitForReady(first.cwd), waitForReady(second.cwd)]);
  ownerA.close();
  assert.equal(await within(pendingA, 2000, "closed session retained its process"), undefined);
  await assertGroupStopped(first.cwd);
  const before = (await readFile(join(second.cwd, "heartbeat"))).length;
  const deadline = performance.now() + 2000;
  let after = before;
  while (after === before && performance.now() < deadline) {
    await delay(20);
    after = (await readFile(join(second.cwd, "heartbeat"))).length;
  }
  assert.ok(after > before, "closing one session killed another session's provider");
  ownerB.cancel();
  assert.equal(await within(pendingB, 2000, "second session cancellation did not settle"), undefined);
  await assertGroupStopped(second.cwd);
});

for (const signal of [{}, { aborted: true }]) {
  test(`serialized cancellation state ${JSON.stringify(signal)} cannot suppress a real native call`, {
    timeout: 15000,
  }, async (t) => {
    const { config, cwd } = await fixture(t, "stderr-limit");
    const owner = createCalls(config, "cline-cli", 10000);
    t.after(() => owner.close());
    assert.deepEqual(
      await owner.call(
        "prompt",
        { session_id: "serialized-signal" },
        {
          cwd,
          signal,
        },
      ),
      { context: "bounded diagnostics" },
    );
  });
}

test("native call ownership preserves real AbortSignal cancellation", posixOnly, async (t) => {
  const { config, cwd } = await fixture(t, "hang");
  const owner = createCalls(config, "cline-cli", 10000);
  const controller = new AbortController();
  t.after(() => owner.close());
  const pending = owner.call(
    "prompt",
    { session_id: "real-signal" },
    {
      cwd,
      signal: controller.signal,
    },
  );
  await waitForReady(cwd);
  controller.abort();
  assert.equal(await within(pending, 2000, "real cancellation signal was discarded"), undefined);
  await assertGroupStopped(cwd);
});
