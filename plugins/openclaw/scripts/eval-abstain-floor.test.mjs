import assert from "node:assert/strict";
import { readFileSync } from "node:fs";
import { dirname, resolve } from "node:path";
import { describe, it } from "node:test";
import { fileURLToPath } from "node:url";
import { parseArgs } from "./eval-abstain-floor.mjs";
import {
  abstainsAt,
  ENGINE_DEFAULT_FLOOR,
  formatTable,
  injectedAt,
  isHitAt,
  parseFloors,
  parseQuestions,
  scoreFloors,
} from "./eval-abstain-floor-score.mjs";

const here = dirname(fileURLToPath(import.meta.url));

const observation = (overrides) => ({
  question: "where do we deploy?",
  expect: "fly.io",
  abstained: false,
  score: null,
  memories: [],
  ...overrides,
});

describe("parseFloors", () => {
  it("parses a comma-separated list and tolerates spacing", () => {
    assert.deepEqual(parseFloors("17, 14,12"), [17, 14, 12]);
    assert.deepEqual(parseFloors("0"), [0]);
    assert.deepEqual(parseFloors("16.5"), [16.5]);
  });

  it("rejects floors above the engine floor, non-numbers, negatives and empty lists", () => {
    assert.throws(() => parseFloors(`${ENGINE_DEFAULT_FLOOR + 1}`), /above the engine floor/);
    assert.throws(() => parseFloors("abc"), /finite number/);
    assert.throws(() => parseFloors("-1"), /finite number/);
    assert.throws(() => parseFloors(" , "), /at least one number/);
  });
});

describe("parseQuestions", () => {
  it("trims entries from a well-formed file", () => {
    assert.deepEqual(parseQuestions([{ question: " q ", expect: " e " }]), [{ question: "q", expect: "e" }]);
  });

  it("rejects non-arrays, empty arrays and incomplete entries", () => {
    assert.throws(() => parseQuestions({}), /must hold an array/);
    assert.throws(() => parseQuestions([]), /no questions/);
    assert.throws(() => parseQuestions([{ question: "q" }]), /question 0 needs/);
    assert.throws(() => parseQuestions([{ question: "", expect: "e" }]), /question 0 needs/);
  });

  it("accepts the committed example file", () => {
    const raw = JSON.parse(readFileSync(resolve(here, "eval-abstain-floor.example.json"), "utf8"));
    assert.equal(parseQuestions(raw).length, 2);
  });
});

describe("abstainsAt", () => {
  it("never abstains when the guarded call returned context", () => {
    const seen = observation({ abstained: false, score: null });
    assert.equal(abstainsAt(seen, 17), false);
    assert.equal(abstainsAt(seen, 0), false);
  });

  it("abstains at every floor when the guarded call reported no lexical score", () => {
    const seen = observation({ abstained: true, score: null });
    assert.equal(abstainsAt(seen, 17), true);
    assert.equal(abstainsAt(seen, 0), true);
  });

  it("abstains only below the floor when the guarded call reported a score", () => {
    const seen = observation({ abstained: true, score: 13 });
    assert.equal(abstainsAt(seen, 17), true);
    assert.equal(abstainsAt(seen, 14), true);
    assert.equal(abstainsAt(seen, 13), false);
    assert.equal(abstainsAt(seen, 12), false);
  });
});

describe("isHitAt and injectedAt", () => {
  it("matches the expected substring case-insensitively", () => {
    const seen = observation({ abstained: true, score: 13, memories: ["We deploy on FLY.IO today"] });
    assert.equal(isHitAt(seen, 12), true);
    assert.equal(isHitAt(seen, 14), false);
  });

  it("is a miss when the memories do not contain the expected substring", () => {
    const seen = observation({ memories: ["We deploy on render"] });
    assert.equal(isHitAt(seen, 12), false);
  });

  it("counts zero injected memories when the floor abstains", () => {
    const seen = observation({ abstained: true, score: 13, memories: ["a", "b", "c"] });
    assert.equal(injectedAt(seen, 14), 0);
    assert.equal(injectedAt(seen, 12), 3);
  });
});

describe("scoreFloors", () => {
  const observations = [
    observation({ expect: "fly.io", abstained: true, score: 13, memories: ["deploys to fly.io", "second"] }),
    observation({ expect: "postgres", abstained: false, memories: ["we run postgres 17"] }),
    observation({ expect: "nothing", abstained: true, score: null, memories: ["unrelated"] }),
  ];

  it("counts hits and averages injected memories over every question", () => {
    assert.deepEqual(scoreFloors(observations, [17, 12]), [
      { floor: 17, hits: 1, total: 3, avgInjected: 1 / 3 },
      { floor: 12, hits: 2, total: 3, avgInjected: 1 },
    ]);
  });

  it("returns zeroed rows for an empty observation set", () => {
    assert.deepEqual(scoreFloors([], [17]), [{ floor: 17, hits: 0, total: 0, avgInjected: 0 }]);
  });
});

describe("formatTable", () => {
  it("renders a Markdown table with two decimals of average", () => {
    const table = formatTable(scoreFloors([observation({ abstained: true, score: null })], [17]));
    assert.equal(
      table,
      [
        "| floor | hits | avg memories injected |",
        "| ----- | ----- | --------------------- |",
        "| 17 | 0/1 | 0.00 |",
      ].join("\n"),
    );
  });
});

describe("parseArgs", () => {
  it("applies the documented defaults and env fallbacks", () => {
    const args = parseArgs(["--questions", "q.json"], { SUPERALIGNED_URL: "http://host:9/", SUPERALIGNED_TOKEN: "t" });
    assert.deepEqual(args, {
      questions: "q.json",
      graph: "default",
      floors: [17, 14, 12],
      url: "http://host:9",
      token: "t",
      limit: 8,
    });
  });

  it("falls back to the local engine URL when nothing is set", () => {
    assert.equal(parseArgs(["--questions", "q.json"], {}).url, "http://127.0.0.1:8787");
  });

  it("reads explicit flags over the environment", () => {
    const args = parseArgs(
      [
        "--questions",
        "q.json",
        "--graph",
        "g",
        "--floors",
        "15",
        "--url",
        "http://x:1",
        "--token",
        "flag",
        "--limit",
        "3",
      ],
      { SUPERALIGNED_URL: "http://host:9", SUPERALIGNED_TOKEN: "env" },
    );
    assert.deepEqual(args, {
      questions: "q.json",
      graph: "g",
      floors: [15],
      url: "http://x:1",
      token: "flag",
      limit: 3,
    });
  });

  it("rejects a missing questions file, stray arguments, valueless flags and a bad limit", () => {
    assert.throws(() => parseArgs([], {}), /--questions is required/);
    assert.throws(() => parseArgs(["questions.json"], {}), /unexpected argument/);
    assert.throws(() => parseArgs(["--questions"], {}), /--questions needs a value/);
    assert.throws(() => parseArgs(["--questions", "q.json", "--limit", "0"], {}), /positive integer/);
  });
});
