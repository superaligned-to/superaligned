import type { ReactElement, ReactNode } from "react";

export type ToolbarProps = { label?: string; children: ReactNode };

export const Toolbar = ({ label, children }: ToolbarProps): ReactElement => (
  <div className="ui-toolbar" role="toolbar" aria-label={label}>
    {children}
  </div>
);
