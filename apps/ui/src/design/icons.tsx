import type { ReactElement } from "react";

export type IconName =
  | "overview"
  | "memories"
  | "activity"
  | "ingestion"
  | "graph"
  | "sun"
  | "moon"
  | "sidebar"
  | "arrow"
  | "check"
  | "alert";

const PATHS: Record<IconName, string> = {
  overview: "M3 3h8v8H3zM13 3h8v5h-8zM13 10h8v11h-8zM3 13h8v8H3z",
  memories: "M4 4h16v16H4zM4 9h16M9 9v11",
  activity: "M3 12h4l3-8 4 16 3-8h4",
  ingestion: "M12 3v12m-5-5 5 5 5-5M4 20h16",
  graph: "M6 6l6 12M6 6l12 2M18 8l-6 10M4.5 4.5h3v3h-3zM16.5 6.5h3v3h-3zM10.5 16.5h3v3h-3z",
  sun: "M12 8a4 4 0 1 0 0 8 4 4 0 0 0 0-8zM12 2v3M12 19v3M2 12h3M19 12h3M5 5l2 2M17 17l2 2M19 5l-2 2M7 17l-2 2",
  moon: "M20 14.5A8 8 0 0 1 9.5 4 8 8 0 1 0 20 14.5z",
  sidebar: "M3 4h18v16H3zM9 4v16",
  arrow: "M5 12h14m-5-5 5 5-5 5",
  check: "M4 12.5l5 5L20 6.5",
  alert: "M12 3l10 18H2zM12 10v5M12 17.5v1",
};

export type IconProps = { name: IconName; size?: number };

export function Icon({ name, size = 18 }: IconProps): ReactElement {
  return (
    <svg
      viewBox="0 0 24 24"
      width={size}
      height={size}
      fill="none"
      stroke="currentColor"
      strokeWidth="1.5"
      strokeLinecap="square"
      strokeLinejoin="miter"
      aria-hidden="true"
      focusable="false"
    >
      <path d={PATHS[name]} />
    </svg>
  );
}

export function Logo({ size = 22 }: { size?: number }): ReactElement {
  return (
    <svg viewBox="0 0 32 32" width={size} height={size} aria-hidden="true" focusable="false">
      <path d="M7 8l9 16M7 8l18 4M25 12l-9 12" fill="none" stroke="currentColor" strokeWidth="1.5" />
      <rect x="3" y="4" width="8" height="8" fill="currentColor" />
      <rect x="21" y="8" width="8" height="8" fill="currentColor" />
      <rect x="12" y="20" width="8" height="8" fill="currentColor" />
    </svg>
  );
}
