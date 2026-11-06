// Memory's downstream patch runs in the SDK hook process, before providers
// receive their deliberately restricted environment. Selection never reads
// settings/credentials or logs, persists, or forwards hook payloads.
import { readFileSync } from "node:fs";
import { isAbsolute, join } from "node:path";

const quote = (value) => `'${value.replaceAll("'", "'\"'\"'")}'`;
const nonempty = (value) => typeof value === "string" && value.length > 0;
const absolute = (value) => typeof value === "string" && isAbsolute(value);
const active = (value) => value && value.enabled !== false && value.disabled !== true;
function json(path) {
  try {
    const value = JSON.parse(readFileSync(path, "utf8"));
    return value && typeof value === "object" && !Array.isArray(value) ? value : undefined;
  } catch {
    // Unreadable/invalid configs are not evidence of a native installation.
    return undefined;
  }
}

function cursorPayload(payload) {
  // Current invocation identity, not ambient editor/project variables inherited
  // by Claude launched inside another agent. Raw fields survive SDK parsing.
  // https://cursor.com/docs/hooks#common-schema
  // This also takes precedence over any stale DEVIN_PROJECT_DIR environment.
  // Devin documents only that inheritable env marker, not a corroborating unique
  // payload identity; selective Devin coexistence must therefore be refused by
  // installation instead of suppressing actual Claude's provider.
  return nonempty(payload.cursor_version) && nonempty(payload.conversation_id) && nonempty(payload.generation_id);
}

function nativeConfigs(payload, env) {
  if (!absolute(env.HOME)) return [];
  const roots = Array.isArray(payload.workspace_roots) ? payload.workspace_roots.filter(absolute) : [];
  // Cursor collects all matching sources; project hooks do not override user
  // hooks. Raw workspace roots, not inherited project env, select project scope.
  return [join(env.HOME, ".cursor", "hooks.json"), ...new Set(roots.map((root) => join(root, ".cursor", "hooks.json")))]
    .map(json)
    .filter((config) => active(config) && config.version === 1);
}

function unquote(encoded) {
  if (!encoded.startsWith("'") || !encoded.endsWith("'")) return undefined;
  const decoded = encoded.slice(1, -1).replaceAll("'\"'\"'", "'");
  return absolute(decoded) && quote(decoded) === encoded ? decoded : undefined;
}

function nativeCommand(command, event) {
  // Strict native CLI registration grammar, not a shell interpreter. Reject env
  // expansion, wrappers, extra commands and marker-only matches. Both paths are
  // explicitly pinned by installation; their current availability must NOT
  // fall through to an imported account's capture when the native account fails.
  if (typeof command !== "string") return false;
  const middle = ` hook cursor ${event} --timeout-ms `;
  const suffix = " # memory-native:cursor";
  if (!command.endsWith(suffix)) return false;
  const split = command.indexOf(middle);
  if (split < 0) return false;
  const remaining = command.slice(split + middle.length, -suffix.length);
  const settings = remaining.indexOf(" --settings-file ");
  if (settings < 0) return false;
  const timeout = remaining.slice(0, settings);
  // Match Rust Options' unsigned integer parsing/range, including an optional
  // leading plus and leading zeros. Budgets are not account ownership evidence.
  if (!/^\+?[0-9]+$/.test(timeout) || Number(timeout) < 1 || Number(timeout) > 30000) return false;
  return !!unquote(command.slice(0, split)) && !!unquote(remaining.slice(settings + " --settings-file ".length));
}

function installed(configs, event) {
  for (const config of configs) {
    const handlers = config.hooks?.[event];
    if (!Array.isArray(handlers)) continue;
    for (const handler of handlers) {
      if (
        !active(handler) ||
        (handler.type && handler.type !== "command") ||
        (handler.matcher && handler.matcher !== "*")
      )
        continue;
      if (nativeCommand(handler.command, event)) return true;
    }
  }
  return false;
}

function owned(entry) {
  const transport = entry.manifest?.transport;
  return (
    entry.manifest?.server?.id === "memory" &&
    transport?.type === "stdio" &&
    absolute(transport.command) &&
    transport.args?.length === 2 &&
    transport.args[0] === "aclp" &&
    transport.args[1] === "serve"
  );
}

export function filterNativeProviders(entries, harness, payload, env = process.env) {
  if (harness !== "claude-code" || !cursorPayload(payload)) return entries;
  const events = { UserPromptSubmit: "beforeSubmitPrompt", PostToolUse: "postToolUse", SessionEnd: "sessionEnd" };
  const event = events[payload.hook_event_name];
  if (!event || !installed(nativeConfigs(payload, env), event)) return entries;
  // Native host account selection supersedes ALL imported Memory accounts,
  // even distinct settings/namespaces. Foreign providers retain objects/order,
  // grants and environment verbatim. Do not mutate shared registry assignments.
  return entries.filter((entry) => !owned(entry));
}
