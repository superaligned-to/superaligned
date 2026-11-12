# Without and with BFM

A fresh Claude Code session on a team's memory: a fictional company, 30,000 memories of generated data. The lines BFM injects are real output; the agent's replies are written as examples.

Without BFM:

```text
$ claude
> I'm about to add Redis for notify retries. Remind me why our job queue is a Postgres table?

Claude: I don't have context on your queue design. Redis with BullMQ gives you retries
and backoff out of the box. Want me to set it up?

> Should I mock the database in my new integration tests?

Claude: Yes, mocking the database keeps tests fast. I'll add a mock layer.
```

With BFM:

```text
$ claude
> I'm about to add Redis for notify retries. Remind me why our job queue is a Postgres table?

BFM adds, before the model runs:
- The job queue is a Postgres table, not Redis, so an enqueue commits or rolls back together with the business write (10 Feb 2026)
- Workers claim jobs with SELECT ... FOR UPDATE SKIP LOCKED, so no second store and no outbox is needed (10 Feb 2026)
- In June 2026 the team re-checked Redis streams and decided to stay on the Postgres jobs table; the revisit threshold is 10x current load (16 Jun 2026)
- Notify fell behind on reminder spikes because the worker claimed only 5 jobs per 5 second poll; the batch size is now 50 (3 Mar 2026)

Claude: Your queue is a Postgres table so an enqueue commits with the business write, and
you re-checked Redis streams in June and stayed. Notify's reminder spikes were a batch
size problem, now 50. Want me to look at the retry backoff instead?

> Should I mock the database in my new integration tests?

BFM adds, before the model runs:
- Tests run against a real Postgres 16 container with production extensions; the database is never mocked (12 May 2026)

Claude: No. Your tests run against a real Postgres 16 container. I'll use that.
```

Both recalls took under 90 ms at 30,000 memories, not counting the embedding call. Nothing was added to the prompt by hand, and the agent never decided to call a memory tool.

A fact that changed keeps both dates. Asking "Which CI do our repos build on?" returns:

```text
- CI runs on Basalt CI up to and including 3 June 2026 (Wednesday 3 June 2026)
- From 4 June 2026 all 31 repositories build on Ember CI; the Basalt CI contract ends on 1 July 2026 (Thursday 4 June 2026)
```

An unrelated prompt gets nothing, not ten loose lines:

```json
"prompt": "Who won the football match last night?",
"context": "",
"abstained": { "similarity": 0.3189, "floor": 0.6 }
```

These are real `POST /v1/recalls` results on the same generated store.
