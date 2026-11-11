type Theme = "light" | "dark";

export interface Pal {
  dark: boolean;
  bg: string;
  fg: string;
  mu: string;
  c: readonly string[];
  k: readonly [string, string, string, string];
}

export const PALS: Record<Theme, Pal> = {
  light: {
    dark: false,
    bg: "#ffffff",
    fg: "#0a0a0a",
    mu: "#6b6b6b",
    c: ["#3b82f6", "#f97316", "#10b981", "#8b5cf6", "#ec4899", "#d4a000", "#06b6d4", "#ef4444", "#64748b"],
    k: ["#8b5cf6", "#ef4444", "#0d9488", "#64748b"],
  },
  dark: {
    dark: true,
    bg: "#0a0a0a",
    fg: "#f5f5f5",
    mu: "#9a9a9a",
    c: ["#60a5fa", "#fb923c", "#34d399", "#a78bfa", "#f472b6", "#facc15", "#22d3ee", "#f87171", "#94a3b8"],
    k: ["#a78bfa", "#f87171", "#2dd4bf", "#8b9bb4"],
  },
};

const hashOf = (id: string): number => {
  let h = 0x811c9dc5;
  for (let i = 0; i < id.length; i++) {
    h = Math.imul(h ^ id.charCodeAt(i), 0x01000193);
  }

  return h >>> 0;
};

export const subColor = (sub: string, pal: Pal): string => pal.c[hashOf(sub) % pal.c.length] ?? pal.mu;

export const rgb01 = (hex: string): [number, number, number] => {
  const n = parseInt(hex.slice(1), 16);
  return [((n >> 16) & 255) / 255, ((n >> 8) & 255) / 255, (n & 255) / 255];
};

export const systemTheme = (): Theme => {
  if (typeof document !== "undefined") {
    const set = document.documentElement.dataset.theme;

    if (set === "dark" || set === "light") {
      return set;
    }
  }

  return typeof window !== "undefined" &&
    typeof window.matchMedia === "function" &&
    window.matchMedia("(prefers-color-scheme: dark)").matches
    ? "dark"
    : "light";
};
