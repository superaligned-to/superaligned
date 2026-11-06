import { expect, test } from "vitest";
import { formatAge } from "./age.ts";
import { formatBytes } from "./bytes.ts";
import { formatCount, formatPercent } from "./count.ts";
import { formatDuration } from "./duration.ts";

test("counts stay exact until they need compact notation", () => {
  expect(formatCount(26339)).toBe("26,339");
  expect(formatCount(1165326)).toBe("1.2M");
});

test("percentages keep one decimal only below ten", () => {
  expect(formatPercent(92.35)).toBe("92%");
  expect(formatPercent(3.25)).toBe("3.3%");
  expect(formatPercent(0)).toBe("0%");
});

test("bytes use decimal units", () => {
  expect(formatBytes(512)).toBe("512 B");
  expect(formatBytes(1_257_429_375)).toBe("1.3 GB");
});

test("ages read relative to now", () => {
  const now = Date.parse("2026-11-07T12:00:00Z");

  expect(formatAge("2026-11-07T11:59:30Z", now)).toBe("just now");
  expect(formatAge("2026-11-07T09:00:00Z", now)).toBe("3h ago");
  expect(formatAge("2026-11-04T12:00:00Z", now)).toBe("3d ago");
  expect(formatAge("not a date", now)).toBe("not a date");
});

test("durations switch from milliseconds to seconds to minutes", () => {
  expect(formatDuration(143)).toBe("143 ms");
  expect(formatDuration(20276)).toBe("20.3 s");
  expect(formatDuration(572500)).toBe("9.5 min");
});
