import { Schema } from "effect";
import { path } from "../../api/path.ts";
import { readOptions } from "../../api/read-options.ts";
import type { Request } from "../../api/request.ts";

const Num = Schema.Number;

const Opt = <A, I>(schema: Schema.Schema<A, I>) => Schema.optionalWith(schema, { exact: true });

const Arrivals = Schema.Struct({ arrived: Num, kept: Num });

export const JanitorRun = Schema.Struct({
  at: Schema.String,
  runId: Schema.String,
  trigger: Schema.String,
  applied: Schema.Boolean,
  jobsLeft: Opt(Num),
  stoppedAtBudget: Opt(Schema.Boolean),
});

export const Overview = Schema.Struct({
  namespace: Schema.String,
  lastWriteAt: Schema.NullOr(Schema.String),
  today: Arrivals,
  weekAverage: Arrivals,
  janitor: Schema.Struct({
    state: Schema.String,
    run: Opt(Schema.NullOr(JanitorRun)),
    pendingActions: Opt(Num),
  }),
  needsYou: Schema.Array(Schema.Struct({ kind: Schema.String, count: Num, text: Schema.String })),
  days: Schema.Array(Schema.Struct({ day: Schema.String, arrived: Num, kept: Num })),
  memories: Opt(
    Schema.Struct({
      totalStored: Num,
      current: Num,
      inactive: Num,
      accessedLast7Days: Num,
      averageAgeDays: Schema.NullOr(Num),
      subjectFillPct: Num,
      ageBuckets: Schema.Array(Schema.Struct({ label: Schema.String, count: Num })),
      oldest: Schema.Array(
        Schema.Struct({ id: Schema.String, preview: Schema.String, created: Schema.String, accessCount: Num }),
      ),
    }),
  ),
  storage: Opt(
    Schema.Struct({
      totalBytes: Num,
      files: Num,
      streams: Schema.Array(Schema.Struct({ name: Schema.String, bytes: Num, files: Num })),
    }),
  ),
});

export type Overview = typeof Overview.Type;

export const CategoryCount = Schema.Struct({
  total: Num,
  groups: Schema.Array(Schema.Struct({ key: Schema.String, count: Num })),
});

export type CategoryCount = typeof CategoryCount.Type;

const Provider = Schema.Struct({
  provider: Opt(Schema.String),
  baseUrl: Opt(Schema.String),
  model: Opt(Schema.String),
  modelFast: Opt(Schema.String),
  modelDeep: Opt(Schema.String),
  dimensions: Opt(Schema.NullOr(Num)),
  keySet: Schema.Boolean,
});

export const Alerts = Schema.Struct({
  problems: Schema.Array(Schema.Struct({ at: Schema.String, level: Schema.String, message: Schema.String })),
  providers: Schema.Struct({ llm: Provider, embeddings: Provider }),
});

export type Alerts = typeof Alerts.Type;

export const Diagnostics = Schema.Struct({ dataDir: Schema.String, namespaces: Num });

export type Diagnostics = typeof Diagnostics.Type;

export const Settings = Schema.Struct({
  janitorClock: Schema.Struct({ timeZone: Schema.String, nextRunAt: Opt(Schema.String) }),
  narrative: Schema.Array(Schema.String),
});

export type Settings = typeof Settings.Type;

export const overviewQueries = (request: Request, namespace: string | undefined) => ({
  overview: readOptions(["overview", namespace], () => request(Overview, path("/v1/overview", { namespace }))),
  categories: readOptions(["count", "category", namespace], () =>
    request(CategoryCount, path("/v1/count", { groupBy: "category", namespace })),
  ),
  alerts: readOptions(["alerts"], () => request(Alerts, "/v1/alerts")),
  diagnostics: readOptions(["diagnostics"], () => request(Diagnostics, "/v1/diagnostics")),
  settings: readOptions(["settings"], () => request(Settings, "/v1/settings")),
});
