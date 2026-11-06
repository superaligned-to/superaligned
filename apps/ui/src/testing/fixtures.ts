export const namespaces = ["team"];

export const overview = {
  namespace: "team",
  lastWriteAt: "2026-11-06T23:02:26.174Z",
  today: { arrived: 3025, kept: 286 },
  weekAverage: { arrived: 12013.4, kept: 9.1 },
  janitor: {
    state: "ran",
    run: {
      at: "2026-11-06T02:01:51.927Z",
      namespace: "team",
      runId: "janitor-4410bbad",
      applied: true,
      trigger: "schedule",
      jobsLeft: 25524,
      stoppedAtBudget: true,
    },
    pendingActions: 0,
  },
  agents: [],
  needsYou: [{ kind: "refused_today", count: 143, text: "143 facts refused today", view: "pipeline", query: {} }],
  days: [
    { day: "2026-11-05", arrived: 7326, kept: 61 },
    { day: "2026-11-06", arrived: 3025, kept: 286 },
  ],
  memories: {
    totalStored: 26887,
    current: 26356,
    inactive: 531,
    accessed: 9637,
    accessedLast7Days: 2553,
    averageAgeDays: 24.1,
    subjectFillPct: 92.35,
    feedback: { used: 0, irrelevant: 0, wrong: 0, records: 0, memories: 0 },
    ageBuckets: [
      { label: "Under 7 days", count: 338 },
      { label: "7–30 days", count: 26018 },
    ],
    oldest: [
      {
        id: "mem-ab2f4216b2730c2389e5e34c",
        preview: "The endurance-cpdp monorepo is checked out locally.",
        created: "2026-10-11T01:08:43.458Z",
        accessCount: 0,
      },
    ],
  },
  storage: {
    dataDir: "/tmp/memory",
    totalBytes: 1257429375,
    files: 28459,
    streams: [{ name: "ingest journal", where: "*/ingest-journal.jsonl", bytes: 551465871, files: 1 }],
    connections: 0,
  },
};

export const categories = {
  groupBy: "category",
  total: 26356,
  groups: [
    { key: "fact", count: 13529 },
    { key: "decision", count: 5701 },
    { key: "procedure", count: 3834 },
    { key: "skill", count: 4 },
  ],
};

export const alerts = {
  problems: [
    {
      at: "2026-11-06T15:07:31.095Z",
      level: "warn",
      message: "scheduled maintenance failed",
      fields: {},
    },
  ],
  providers: {
    llm: { provider: "openai", baseUrl: "https://llm.test/v1", modelFast: "deepseek-v4.1-flash", keySet: true },
    embeddings: {
      baseUrl: "http://127.0.0.1:11434/v1",
      model: "qwen3-embedding:0.6b",
      dimensions: 1024,
      keySet: false,
    },
  },
};

export const diagnostics = { dataDir: "/tmp/memory", namespaces: 1, modelFast: "deepseek-v4.1-flash", modelDeep: null };

export const settings = {
  values: {},
  sources: {},
  readOnly: {},
  secrets: {},
  janitorClock: { timeZone: "Europe/Rome", nextRunAt: "2026-11-07T02:00:00.000Z" },
  narrative: [],
  audit: [],
};

export const memories = {
  namespace: "team",
  namespaces: ["team"],
  total: 26356,
  nextCursor: "c2",
  memories: [],
  items: [
    {
      id: "mem-5a41725e5b4169b3ab966abd",
      title: "Goal for the plasma work…",
      namespace: "team",
      kind: "memory",
      content: "Goal for the plasma work is to push everything to main once all background work completes.",
      category: "commitment",
      importance: 0.75,
      created: "2026-11-06T23:02:25.310Z",
      entityRef: "project:plasma",
    },
  ],
};

export const memoryFile = {
  locator: "postgres:4fd9a4d1:mem-5a41725e5b4169b3ab966abd",
  frontmatter: { id: "mem-5a41725e5b4169b3ab966abd", category: "commitment", tags: ["plasma"] },
  content: "Goal for the plasma work is to push everything to main once all background work completes.",
};

const counts = { observes: 45541, recalls: 2211, packedTokens: 2224491 };

export const activity = {
  namespace: "team",
  window: { from: "2026-10-30T23:11:56.938Z", to: "2026-11-06T23:11:56.938Z" },
  events: [],
  cursor: null,
  total: 47752,
  sessions: [
    {
      id: '["team","local","bf16ab68"]',
      tokenId: "local",
      sessionKey: "bf16ab68-b3a8-4323-9512-d4f24de133db",
      firstAt: "2026-11-06T20:34:00.223Z",
      lastAt: "2026-11-06T23:07:06.013Z",
      observes: 230,
      recalls: 26,
      packedTokens: 27973,
    },
  ],
  sessionCursor: null,
  sessionTotal: 157,
  days: [
    { day: "2026-11-05", ...counts },
    { day: "2026-11-06", ...counts },
  ],
  agents: [{ tokenId: "local", sessions: 123, ...counts }],
  totals: { ...counts, sessions: 157, unlinked: 22 },
  coverage: {},
};

export const recallJournal = {
  namespace: "team",
  cursor: null,
  limit: 25,
  clamped: false,
  entries: [
    {
      at: "2026-11-06T23:06:13.012Z",
      seq: 222,
      tokenId: "local",
      namespace: "team",
      sessionKey: "242f4ebc-f2f8-4612-b976-b27bfb676c07",
      prompt: "Which datastore should this project use?",
      context: "Use PostgreSQL for the project datastore.",
      seeds: [{ id: "mem-1138bea1b5431dd17035f9bf", score: 1 }],
      selectedIds: ["mem-1138bea1b5431dd17035f9bf"],
      packedTokens: 812,
      truncated: false,
      latencyMs: 143,
    },
  ],
};

export const ingestHealth = {
  namespace: "team",
  window: { from: "2026-11-05T23:00:00.000Z", to: "2026-11-06T23:00:00.000Z" },
  baseline: { from: "2026-10-29T23:00:00.000Z", to: "2026-11-05T23:00:00.000Z" },
  observations: 3025,
  bufferVerdicts: { queued: 2800, held: 0, below_min_chars: 200, deduped: 25, empty: 0 },
  extractions: 120,
  factsProduced: 431,
  stageErrors: 4,
  written: 286,
  rejected: { duplicate: 90, judge: 40, importance: 15, never_store: 0, credential: 0, semantic_duplicate: 0 },
  lastWriteAt: "2026-11-06T23:02:26.174Z",
  yieldPct: 66.4,
  duplicateShare: 0.62,
  droppedAppends: 0,
  baselineObservations: 12000,
  writtenPerDay: [{ day: "2026-11-06", written: 286 }],
  observedPerDay: [{ day: "2026-11-06", observed: 3025 }],
  alarms: {},
};

export const ingestJournal = {
  namespace: "team",
  nextCursor: null,
  total: 1165326,
  limit: 30,
  clamped: false,
  entries: [
    {
      at: "2026-11-06T23:07:25.146Z",
      namespace: "team",
      sessionKey: "bf16ab68-b3a8-4323-9512-d4f24de133db",
      observationId: "0ce517e3-b7ea-4562-bd5b-2947c64feded",
      stage: "persist",
      verdict: "judge",
      detail: "Transient project status.",
      text: "Project plasma is mid-cutover from TypeScript to Rust.",
      factIndex: 0,
    },
  ],
};

export const janitorRuns = [
  {
    at: "2026-11-06T02:01:51.927Z",
    namespace: "team",
    runId: "janitor-4410bbad",
    applied: true,
    trigger: "schedule",
    duplicates: 2,
    contradictions: 0,
    entityMerges: 1,
    derivations: 0,
    governanceActions: 0,
    jobsLeft: 25524,
  },
];

export const janitorRun = {
  entry: janitorRuns[0],
  proposal: {
    runId: "janitor-4410bbad",
    namespace: "team",
    at: "2026-11-06T02:01:51.927Z",
    mode: "apply",
    applied: ["act-1"],
    actions: [
      {
        id: "act-1",
        kind: "duplicate",
        memberIds: ["mem-a", "mem-b"],
        reason: "same content",
        detail: "Two memories state the same datastore choice.",
        targets: [],
        applied: true,
        reversible: true,
      },
    ],
  },
};

export const changes = {
  namespace: "team",
  namespaces: ["team"],
  window: { from: "2026-10-30T23:12:42.374Z", to: "2026-11-06T23:12:42.374Z" },
  changes: [
    {
      kind: "new",
      label: "new",
      id: "mem-5a41725e5b4169b3ab966abd",
      at: "2026-11-06T23:02:25.310Z",
      namespace: "team",
    },
  ],
  totals: { new: 328, superseded: 7, retracted: 0 },
  total: 335,
  limit: 12,
  nextCursor: null,
  coverage: {},
};

export const noRuleProposals = { proposals: [], total: 0, limit: 20, nextCursor: null };

export const dashboard = {
  "/v1/namespaces": namespaces,
  "/v1/overview": overview,
  "/v1/count": categories,
  "/v1/alerts": alerts,
  "/v1/diagnostics": diagnostics,
  "/v1/settings": settings,
  "/v1/memories": memories,
  "/v1/get": memoryFile,
  "/v1/activity": activity,
  "/v1/recall-journal": recallJournal,
  "/v1/ingest-health": ingestHealth,
  "/v1/ingest-journal": ingestJournal,
  "/v1/janitor/runs": janitorRuns,
  "/v1/janitor/run": janitorRun,
  "/v1/changes": changes,
  "/v1/rule-proposals": noRuleProposals,
};
