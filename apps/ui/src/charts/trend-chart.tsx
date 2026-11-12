import type { ReactElement } from "react";
import { useState } from "react";
import { formatCount } from "../format/count.ts";
import { areaPath, curvePath, niceMax } from "./curve.ts";

export type SeriesTone = "accent" | "ok" | "muted";

export type Series = { label: string; values: readonly number[]; tone: SeriesTone };

export type TrendChartProps = { labels: readonly string[]; series: readonly Series[]; label: string };

const WIDTH = 600;

const HEIGHT = 160;

const PAD = 6;

export function TrendChart({ labels, series, label }: TrendChartProps): ReactElement {
  const [hover, setHover] = useState<number | null>(null);

  const max = niceMax(Math.max(0, ...series.flatMap((s) => s.values)));

  const step = labels.length > 1 ? (WIDTH - PAD * 2) / (labels.length - 1) : 0;

  const x = (i: number): number => PAD + i * step;

  const y = (v: number): number => HEIGHT - PAD - (v / max) * (HEIGHT - PAD * 2);

  const points = (values: readonly number[]) => values.map((v, i) => ({ x: x(i), y: y(v) }));

  const at = hover === null ? null : labels[hover];

  return (
    <figure className="trend" aria-label={label}>
      <div className="trend__plot">
        <span className="trend__max">{formatCount(max)}</span>
        <svg viewBox={`0 0 ${WIDTH} ${HEIGHT}`} preserveAspectRatio="none" role="img" aria-label={label}>
          <line className="trend__grid" x1={0} x2={WIDTH} y1={y(max / 2)} y2={y(max / 2)} />
          <line className="trend__base" x1={0} x2={WIDTH} y1={y(0)} y2={y(0)} />
          {series.map((s) => (
            <g key={s.label} className={`trend__series trend__series--${s.tone}`}>
              <path className="trend__area" d={areaPath(points(s.values), y(0))} />
              <path className="trend__line" d={curvePath(points(s.values))} />
            </g>
          ))}
          {hover !== null ? <line className="trend__cursor" x1={x(hover)} x2={x(hover)} y1={0} y2={HEIGHT} /> : null}
          {labels.map((day, i) => (
            <rect
              key={day}
              className="trend__hit"
              x={x(i) - step / 2}
              y={0}
              width={Math.max(step, 1)}
              height={HEIGHT}
              onPointerEnter={() => setHover(i)}
              onPointerLeave={() => setHover(null)}
            />
          ))}
        </svg>
      </div>
      <figcaption className="trend__legend">
        <span className="trend__day">{at ?? `${labels[0] ?? ""} to ${labels.at(-1) ?? ""}`}</span>
        {series.map((s) => (
          <span key={s.label} className={`trend__key trend__key--${s.tone}`}>
            <i aria-hidden="true" />
            {s.label}
            {hover !== null ? <b>{formatCount(s.values[hover] ?? 0)}</b> : null}
          </span>
        ))}
      </figcaption>
      <table className="ui-visually-hidden">
        <caption>{label}</caption>
        <thead>
          <tr>
            <th scope="col">Day</th>
            {series.map((s) => (
              <th key={s.label} scope="col">
                {s.label}
              </th>
            ))}
          </tr>
        </thead>
        <tbody>
          {labels.map((day, i) => (
            <tr key={day}>
              <th scope="row">{day}</th>
              {series.map((s) => (
                <td key={s.label}>{formatCount(s.values[i] ?? 0)}</td>
              ))}
            </tr>
          ))}
        </tbody>
      </table>
    </figure>
  );
}
