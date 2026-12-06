#!/usr/bin/env node
import { readFileSync } from "node:fs";
import { formatTable, parseFloors, parseQuestions, scoreFloors } from "./eval-abstain-floor-score.mjs";

const DEFAULT_URL = "http://127.0.0.1:8787";
const DEFAULT_GRAPH = "default";
const DEFAULT_FLOORS = "17,14,12";
const DEFAULT_LIMIT = 8;

const USAGE = `usage: node scripts/eval-abstain-floor.mjs --questions <file.json> [options]

  --questions <file>  JSON array of { "question": string, "expect": string } (required)
  --graph <name>      graph to recall from (default "${DEFAULT_GRAPH}")
  --floors <list>     comma-separated floors to score, none above 17 (default "${DEFAULT_FLOORS}")
  --url <url>         engine base URL (default $SUPERALIGNED_URL or "${DEFAULT_URL}")
  --token <token>     bearer token (default $SUPERALIGNED_TOKEN)
  --limit <n>         memories per recall (default ${DEFAULT_LIMIT})`;

function parseArgs(argv, env) {
  const flags = new Map();
  for (let index = 0; index < argv.length; index += 1) {
    const arg = argv[index];
    if (!arg.startsWith("--")) {
      throw new Error(`unexpected argument "${arg}"`);
    }
    const next = argv[index + 1];
    if (next === undefined || next.startsWith("--")) {
      throw new Error(`${arg} needs a value`);
    }
    flags.set(arg.slice(2), next);
    index += 1;
  }
  const questions = flags.get("questions");
  if (questions === undefined) {
    throw new Error("--questions is required");
  }
  const limit = Number(flags.get("limit") ?? DEFAULT_LIMIT);
  if (!Number.isInteger(limit) || limit < 1) {
    throw new Error("--limit must be a positive integer");
  }
  return {
    questions,
    graph: flags.get("graph") ?? DEFAULT_GRAPH,
    floors: parseFloors(flags.get("floors") ?? DEFAULT_FLOORS),
    url: (flags.get("url") ?? env.SUPERALIGNED_URL ?? DEFAULT_URL).replace(/\/+$/, ""),
    token: flags.get("token") ?? env.SUPERALIGNED_TOKEN,
    limit,
  };
}

async function recall(args, body) {
  const response = await fetch(`${args.url}/v1/graphs/${encodeURIComponent(args.graph)}/recalls`, {
    method: "POST",
    headers: {
      "content-type": "application/json",
      ...(args.token === undefined ? {} : { authorization: `Bearer ${args.token}` }),
    },
    body: JSON.stringify(body),
  });
  if (!response.ok) {
    throw new Error(`recall failed with ${response.status}: ${await response.text()}`);
  }
  return await response.json();
}

async function observe(args, entry) {
  const base = { prompt: entry.question, limit: args.limit, withMemories: true, includeSource: false };
  const guarded = await recall(args, { ...base, abstain: true });
  const open = await recall(args, { ...base, abstain: false });
  const abstained = guarded.abstained ?? null;
  return {
    question: entry.question,
    expect: entry.expect,
    abstained: abstained !== null,
    score: abstained === null ? null : (abstained.score ?? null),
    memories: (open.memories ?? []).map((memory) => String(memory.content ?? "")),
  };
}

async function main() {
  const args = parseArgs(process.argv.slice(2), process.env);
  const questions = parseQuestions(JSON.parse(readFileSync(args.questions, "utf8")));
  const observations = [];
  for (const entry of questions) {
    observations.push(await observe(args, entry));
  }
  console.log(formatTable(scoreFloors(observations, args.floors)));
}

if (import.meta.url === `file://${process.argv[1]}`) {
  main().catch((error) => {
    console.error(`eval-abstain-floor  ${error.message}`);
    console.error(USAGE);
    process.exit(1);
  });
}

export { parseArgs, USAGE };
