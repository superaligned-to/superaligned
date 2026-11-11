import assert from "node:assert/strict";
import { test } from "node:test";
import { errorText } from "./tauri.ts";

test("errorText reads Error messages", () => {
  assert.equal(errorText(new Error("boom")), "boom");
});

test("errorText stringifies other values", () => {
  assert.equal(errorText("nope"), "nope");
  assert.equal(errorText(7), "7");
});
