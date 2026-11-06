import type { ReactElement, ReactNode } from "react";

export type BadgeTone = "neutral" | "accent" | "ok" | "warn" | "danger";

export type BadgeProps = { tone?: BadgeTone; dot?: boolean; children: ReactNode };

export const Badge = ({ tone = "neutral", dot, children }: BadgeProps): ReactElement => (
  <span className={`ui-badge ui-badge--${tone}`}>
    {dot ? <i className="ui-badge__dot" aria-hidden="true" /> : null}
    {children}
  </span>
);
