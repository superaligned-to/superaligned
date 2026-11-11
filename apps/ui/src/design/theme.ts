export type Theme = "dark" | "light";

const KEY = "memory-ui-theme";

const stored = (): Theme | null => {
  try {
    const v = localStorage.getItem(KEY);

    return v === "dark" || v === "light" ? v : null;
  } catch {
    return null;
  }
};

const forced = (): Theme | null => {
  const v = new URLSearchParams(window.location.search).get("theme");

  return v === "dark" || v === "light" ? v : null;
};

export const resolveTheme = (): Theme =>
  forced() ?? stored() ?? (window.matchMedia("(prefers-color-scheme: light)").matches ? "light" : "dark");

export const currentTheme = (): Theme => (document.documentElement.dataset.theme === "light" ? "light" : "dark");

export const applyTheme = (t: Theme): void => {
  document.documentElement.dataset.theme = t;

  const meta = document.querySelector('meta[name="theme-color"]');

  meta?.setAttribute("content", t === "light" ? "#f6f4ef" : "#0c0f17");

  window.dispatchEvent(new Event("memory-theme"));
};

export const saveTheme = (t: Theme): void => {
  try {
    localStorage.setItem(KEY, t);
  } catch {
    return;
  }
};
