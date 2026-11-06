import type { ReactElement, ReactNode } from "react";
import { cx } from "./cx.ts";

export type PanelProps = { title: string; actions?: ReactNode; wide?: boolean; full?: boolean; children: ReactNode };

export const Panel = ({ title, actions, wide, full, children }: PanelProps): ReactElement => (
  <section className={cx("ui-panel", wide && "ui-panel--wide", full && "ui-panel--full")} aria-label={title}>
    <header className="ui-panel__head">
      <h2>{title}</h2>
      {actions}
    </header>
    <div className="ui-panel__body">{children}</div>
  </section>
);
