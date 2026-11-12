import type { ReactElement, ReactNode } from "react";

export type StatProps = { label: string; value: ReactNode; hint?: ReactNode; spark?: ReactNode };

export const NoData = (): ReactElement => <span className="ui-stat__none">No data</span>;

export const Stat = ({ label, value, hint, spark }: StatProps): ReactElement => (
  <div className="ui-stat">
    <span className="ui-stat__label">{label}</span>
    <span className="ui-stat__value">{value}</span>
    {hint !== undefined ? <span className="ui-stat__hint">{hint}</span> : null}
    {spark}
  </div>
);
