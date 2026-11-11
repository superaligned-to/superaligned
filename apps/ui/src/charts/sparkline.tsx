import type { ReactElement } from "react";
import { areaPath, curvePath } from "./curve.ts";

export type SparklineProps = { values: readonly number[]; label: string };

const W = 120;

const H = 32;

export function Sparkline({ values, label }: SparklineProps): ReactElement {
  const max = Math.max(1, ...values);

  const step = values.length > 1 ? W / (values.length - 1) : 0;

  const pts = values.map((v, i) => ({ x: i * step, y: H - 2 - (v / max) * (H - 4) }));

  return (
    <svg className="spark" viewBox={`0 0 ${W} ${H}`} preserveAspectRatio="none" role="img" aria-label={label}>
      <path className="spark__area" d={areaPath(pts, H)} />
      <path className="spark__line" d={curvePath(pts)} />
    </svg>
  );
}
