const MINUTE = 60_000;

const HOUR = 60 * MINUTE;

const DAY = 24 * HOUR;

export function formatAge(iso: string, now: number = Date.now()): string {
  const at = Date.parse(iso);

  if (Number.isNaN(at)) {
    return iso;
  }

  const span = Math.max(0, now - at);

  if (span < MINUTE) {
    return "just now";
  }

  if (span < HOUR) {
    return `${Math.floor(span / MINUTE)}m ago`;
  }

  if (span < DAY) {
    return `${Math.floor(span / HOUR)}h ago`;
  }

  return `${Math.floor(span / DAY)}d ago`;
}

export function formatStamp(iso: string): string {
  const at = new Date(iso);

  if (Number.isNaN(at.getTime())) {
    return iso;
  }

  return at.toLocaleString("en-GB", { day: "2-digit", month: "short", hour: "2-digit", minute: "2-digit" });
}
