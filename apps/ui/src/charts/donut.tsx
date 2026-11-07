import type { ReactElement } from "react";
import { formatCount } from "../format/count.ts";
import { arcPath } from "./curve.ts";

export type Slice = { label: string; value: number };

export type DonutProps = { slices: readonly Slice[]; label: string; total?: number };

const TONES = ["accent", "ok", "soft"] as const;

export function shares(slices: readonly Slice[]): { label: string; value: number; tone: string }[] {
  const sorted = [...slices].filter((s) => s.value > 0).sort((a, b) => b.value - a.value);

  const top = sorted.slice(0, TONES.length).map((s, i) => ({ ...s, tone: TONES[i] ?? "rest" }));

  const rest = sorted.slice(TONES.length).reduce((sum, s) => sum + s.value, 0);

  return rest > 0 ? [...top, { label: "other", value: rest, tone: "rest" }] : top;
}

export function Donut({ slices, label, total }: DonutProps): ReactElement {
  const parts = shares(slices);

  const sum = parts.reduce((acc, p) => acc + p.value, 0);

  let angle = -Math.PI / 2;

  return (
    <figure className="donut" aria-label={label}>
      <svg viewBox="0 0 120 120" role="img" aria-label={label}>
        {sum === 0 ? <circle className="donut__empty" cx={60} cy={60} r={46} /> : null}
        {parts.map((p) => {
          const span = (p.value / sum) * Math.PI * 2;

          const d = arcPath(60, 60, 38, 54, angle, angle + span - (parts.length > 1 ? 0.02 : 0));

          angle += span;

          return <path key={p.label} className={`donut__slice donut__slice--${p.tone}`} d={d} />;
        })}
        <text className="donut__total" x={60} y={58} textAnchor="middle">
          {formatCount(total ?? sum)}
        </text>
        <text className="donut__caption" x={60} y={74} textAnchor="middle">
          total
        </text>
      </svg>
      <figcaption className="donut__legend">
        {parts.map((p) => (
          <span key={p.label} className={`donut__key donut__key--${p.tone}`}>
            <i aria-hidden="true" />
            <span>{p.label}</span>
            <b>{sum === 0 ? "0%" : `${Math.round((p.value / sum) * 100)}%`}</b>
          </span>
        ))}
      </figcaption>
    </figure>
  );
}
