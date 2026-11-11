import { errorText, invoke, need, type Status } from "./tauri.ts";

const dot = need("dot", HTMLSpanElement);
const title = need("title", HTMLHeadingElement);
const detail = need("detail", HTMLParagraphElement);
const note = need("note", HTMLParagraphElement);
const start = need("start", HTMLButtonElement);
const retry = need("retry", HTMLButtonElement);
const settings = need("settings", HTMLAnchorElement);

const titles = {
  healthy: "Opening the dashboard",
  degraded: "memory is running with problems",
  down: "memory is not running",
};

const show = (status: Status) => {
  dot.className = `dot ${status.state}`;
  title.textContent = titles[status.state];
  detail.textContent = status.detail;
  start.hidden = status.state !== "down";
};

const refresh = async () => {
  try {
    show(await invoke<Status>("retry"));
  } catch (error) {
    show({ state: "down", detail: errorText(error) });
  }
};

start.addEventListener("click", async () => {
  start.disabled = true;
  note.textContent = "Starting memory...";

  try {
    await invoke<string>("start_daemon");
    note.textContent = "";
  } catch (error) {
    note.textContent = errorText(error);
  } finally {
    start.disabled = false;
  }

  await refresh();
});

retry.addEventListener("click", refresh);

settings.addEventListener("click", (event) => {
  event.preventDefault();
  location.href = "settings.html";
});

const first = async () => {
  try {
    show((await invoke<{ status: Status }>("info")).status);
  } catch (error) {
    show({ state: "down", detail: errorText(error) });
  }
};

void first();

setInterval(() => void refresh(), 4000);
