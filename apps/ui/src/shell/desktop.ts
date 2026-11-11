export const isDesktop = (search: string, root: HTMLElement): boolean =>
  root.dataset.desktop !== undefined || new URLSearchParams(search).get("shell") === "desktop";

export const bindDesktop = (win: Window, root: HTMLElement): void => {
  if (!isDesktop(win.location.search, root)) {
    return;
  }

  root.dataset.desktop = "";

  const sync = (): void => {
    root.dataset.focus = win.document.hasFocus() ? "focused" : "blurred";
  };

  win.addEventListener("focus", sync);
  win.addEventListener("blur", sync);
  sync();
};
