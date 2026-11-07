import type { ReactElement, ReactNode } from "react";
import { formatCount } from "../format/count.ts";

export type Bar = { label: ReactNode; value: number; key: string; display?: string };

export type BarListProps = { bars: readonly Bar[]; label: string };

export function BarList({ bars, label }: BarListProps): ReactElement | null {
  const max = Math.max(0, ...bars.map((b) => b.value));

  if (bars.length === 0) {
    return null;
  }

  return (
    <ul className="bars" aria-label={label}>
      {bars.map((b) => (
        <li key={b.key}>
          <span className="bars__label">{b.label}</span>
          <span className="bars__track" aria-hidden="true">
            <i style={{ width: `${max === 0 || b.value === 0 ? 0 : Math.max(1.5, (b.value / max) * 100)}%` }} />
          </span>
          <span className="bars__value">{b.display ?? formatCount(b.value)}</span>
        </li>
      ))}
    </ul>
  );
}
