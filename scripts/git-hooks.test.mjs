import assert from "node:assert/strict";
import { spawnSync } from "node:child_process";
import { accessSync, constants, mkdtempSync, rmSync, writeFileSync } from "node:fs";
import { tmpdir } from "node:os";
import { join, resolve } from "node:path";
import test from "node:test";

const dir = resolve(import.meta.dirname, "..", ".githooks");
const commitMsg = join(dir, "commit-msg");
const prePush = join(dir, "pre-push");
const zero = "0".repeat(40);
const oid = "a".repeat(40);

const runMsg = (msg) => {
  const tmp = mkdtempSync(join(tmpdir(), "hook-"));
  const f = join(tmp, "MSG");
  writeFileSync(f, msg);
  const res = spawnSync("bash", [commitMsg, f], { encoding: "utf8" });
  rmSync(tmp, { recursive: true });
  return res.status;
};

const runPush = (lines) =>
  spawnSync("bash", [prePush, "origin", "x"], {
    input: `${lines.join("\n")}\n`,
    encoding: "utf8",
  });

const push = (ref, loid = oid) => `${ref} ${loid} ${ref} ${zero}`;

test("hooks are executable", () => {
  accessSync(commitMsg, constants.X_OK);
  accessSync(prePush, constants.X_OK);
});

const msgCases = [
  ["single title", "feat(release): add x\n", 0],
  ["title with bang", "fix!: drop y\n", 0],
  ["comment block", "feat: ok\n\n# Please enter\n# more\n", 0],
  ["scissors", "feat: ok\n# ------------------------ >8 ------------------------\ndiff junk\n", 0],
  ["body", "feat: ok\n\nbody text\n", 1],
  ["trailer", "feat: ok\n\nCo-Authored-By: A <a@b.c>\n", 1],
  ["merge", "Merge branch 'x'\n", 1],
  ["fixup", "fixup! feat: ok\n", 1],
  ["uppercase", "feat: Bad\n", 1],
  ["unknown type", "wip: thing\n", 1],
  ["missing colon space", "feat:thing\n", 1],
  ["empty", "\n# only comment\n", 1],
];
for (const [name, msg, code] of msgCases) {
  test(`commit-msg ${name}`, () => assert.equal(runMsg(msg), code));
}

const pushCases = [
  ["feature/x", [push("refs/heads/feature/x")], 0],
  ["feat/bfm-versioning", [push("refs/heads/feat/bfm-versioning")], 0],
  ["release/v0.1.0", [push("refs/heads/release/v0.1.0")], 0],
  ["main", [push("refs/heads/main")], 0],
  ["tag", [push("refs/tags/v0.1.0")], 0],
  ["deletion", [`(delete) ${zero} refs/heads/wip ${oid}`], 0],
  ["sha256 deletion", [`(delete) ${"0".repeat(64)} refs/heads/wip ${oid}`], 0],
  ["wip", [push("refs/heads/wip")], 1],
  ["dev", [push("refs/heads/dev")], 1],
  ["feature/", [push("refs/heads/feature/")], 1],
  ["Feature/x", [push("refs/heads/Feature/x")], 1],
  ["mixed", [push("refs/heads/feat/ok"), push("refs/heads/wip"), push("refs/heads/dev")], 1],
];
for (const [name, lines, code] of pushCases) {
  test(`pre-push ${name}`, () => assert.equal(runPush(lines).status, code));
}

test("pre-push names every invalid branch", () => {
  const res = runPush([push("refs/heads/wip"), push("refs/heads/dev")]);
  assert.match(res.stderr, /wip/);
  assert.match(res.stderr, /dev/);
});
