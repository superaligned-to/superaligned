import type { ReactElement } from "react";
import { useState } from "react";
import { Badge } from "../../controls/badge.tsx";
import type { Alerts, Overview } from "./api.ts";

type Step = { id: string; title: string; body: string; cmd: string | null; done: boolean };

export function steps(data: Overview, alerts: Alerts | undefined): readonly Step[] {
  const mem = data.memories?.current ?? 0;

  return [
    {
      id: "server",
      title: "Server running",
      body: "The memory daemon is answering on this machine.",
      cmd: null,
      done: true,
    },
    {
      id: "model",
      title: "Connect a model",
      body: "Extraction needs a model. Sign in with ChatGPT or set a provider key.",
      cmd: "memory login",
      done: alerts?.providers.llm.keySet === true,
    },
    {
      id: "harness",
      title: "Connect your agent",
      body: "Install the hooks so your coding agent streams sessions to memory.",
      cmd: "memory install claude-code",
      done: data.days.some((d) => d.arrived > 0),
    },
    {
      id: "memory",
      title: "Capture a first memory",
      body: "Work as usual. Facts, decisions and preferences are extracted after a short idle.",
      cmd: "memory stats",
      done: mem > 0,
    },
    {
      id: "recall",
      title: "See it recalled",
      body: "Start a new session. Relevant memories are injected before your first prompt.",
      cmd: "memory doctor",
      done: (data.memories?.accessedLast7Days ?? 0) > 0,
    },
  ];
}

function Command({ cmd }: { cmd: string }): ReactElement {
  const [copied, setCopied] = useState(false);

  return (
    <button
      type="button"
      className="cmd"
      onClick={() => {
        void navigator.clipboard?.writeText(cmd).then(() => {
          setCopied(true);
          window.setTimeout(() => setCopied(false), 1400);
        });
      }}
    >
      <code>{cmd}</code>
      <span>{copied ? "copied" : "copy"}</span>
    </button>
  );
}

export function Onboarding({ data, alerts }: { data: Overview; alerts: Alerts | undefined }): ReactElement | null {
  const list = steps(data, alerts);

  const next = list.findIndex((s) => !s.done);

  if (next === -1) {
    return null;
  }

  return (
    <section className="onboard" aria-label="Get started">
      <header className="onboard__head">
        <h2>Get started</h2>
        <Badge tone="accent">
          {list.filter((s) => s.done).length} of {list.length}
        </Badge>
      </header>
      <ol className="onboard__steps">
        {list.map((s, i) => (
          <li
            key={s.id}
            className={`onboard__step${s.done ? " is-done" : ""}${i === next ? " is-next" : ""}`}
            aria-current={i === next ? "step" : undefined}
          >
            <span className="onboard__n" aria-hidden="true">
              {s.done ? "✓" : i + 1}
            </span>
            <div>
              <h3>{s.title}</h3>
              {i === next ? <p>{s.body}</p> : null}
              {i === next && s.cmd ? <Command cmd={s.cmd} /> : null}
            </div>
          </li>
        ))}
      </ol>
    </section>
  );
}
