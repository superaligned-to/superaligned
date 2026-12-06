export const ENGINE_DEFAULT_FLOOR = 17;

export function parseFloors(raw) {
  const parts = String(raw)
    .split(",")
    .map((part) => part.trim())
    .filter((part) => part.length > 0);
  if (parts.length === 0) {
    throw new Error("--floors needs at least one number");
  }
  return parts.map((part) => {
    const floor = Number(part);
    if (!Number.isFinite(floor) || floor < 0) {
      throw new Error(`floor "${part}" must be a finite number greater than or equal to 0`);
    }
    // The probe only sees scores the engine already rejected at its own floor, so a higher floor is unobservable.
    if (floor > ENGINE_DEFAULT_FLOOR) {
      throw new Error(`floor ${floor} is above the engine floor ${ENGINE_DEFAULT_FLOOR} and cannot be evaluated`);
    }
    return floor;
  });
}

export function parseQuestions(raw) {
  if (!Array.isArray(raw)) {
    throw new Error("the questions file must hold an array of { question, expect } objects");
  }
  if (raw.length === 0) {
    throw new Error("the questions file holds no questions");
  }
  return raw.map((entry, index) => {
    const question = typeof entry?.question === "string" ? entry.question.trim() : "";
    const expect = typeof entry?.expect === "string" ? entry.expect.trim() : "";
    if (question.length === 0 || expect.length === 0) {
      throw new Error(`question ${index} needs a non-empty "question" and "expect"`);
    }
    return { question, expect };
  });
}

export function abstainsAt(observation, floor) {
  if (!observation.abstained) {
    return false;
  }
  return observation.score === null || observation.score === undefined || observation.score < floor;
}

export function isHitAt(observation, floor) {
  if (abstainsAt(observation, floor)) {
    return false;
  }
  const needle = observation.expect.toLowerCase();
  return observation.memories.some((content) => content.toLowerCase().includes(needle));
}

export function injectedAt(observation, floor) {
  return abstainsAt(observation, floor) ? 0 : observation.memories.length;
}

export function scoreFloors(observations, floors) {
  const total = observations.length;
  return floors.map((floor) => {
    const hits = observations.filter((observation) => isHitAt(observation, floor)).length;
    const injected = observations.reduce((sum, observation) => sum + injectedAt(observation, floor), 0);
    return { floor, hits, total, avgInjected: total === 0 ? 0 : injected / total };
  });
}

export function formatTable(rows) {
  const lines = ["| floor | hits | avg memories injected |", "| ----- | ----- | --------------------- |"];
  for (const row of rows) {
    lines.push(`| ${row.floor} | ${row.hits}/${row.total} | ${row.avgInjected.toFixed(2)} |`);
  }
  return lines.join("\n");
}
