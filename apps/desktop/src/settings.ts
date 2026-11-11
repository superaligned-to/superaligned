import { checkGpu, errorText, type Info, invoke, need } from "./tauri.ts";

const rows = need("rows", HTMLDListElement);
const note = need("note", HTMLParagraphElement);
const reveal = need("reveal", HTMLButtonElement);
const docs = need("docs", HTMLButtonElement);
const back = need("back", HTMLButtonElement);

const add = (label: string, value: string, tone = "") => {
  const dt = document.createElement("dt");
  const dd = document.createElement("dd");

  dt.textContent = label;
  dd.textContent = value;

  if (tone) {
    dd.className = tone;
  }

  rows.append(dt, dd);
};

const render = async () => {
  const info = await invoke<Info>("info");
  const gpu = await checkGpu();

  await invoke<void>("report_gpu", { gpu });

  rows.replaceChildren();
  add("Version", info.version);
  add("Status", `${info.status.state}: ${info.status.detail}`, info.status.state);
  add("API", info.api);
  add("Dashboard", info.dashboard || "built-in dashboard not found");
  add("Config file", info.config_path);

  if (info.config_error) {
    add("Config error", info.config_error, "bad");
  }

  add("memory binary", info.binary ?? "not found", info.binary ? "" : "bad");
  add(
    "Quick recall shortcut",
    info.shortcut_error ? `${info.shortcut} (not registered: ${info.shortcut_error})` : info.shortcut,
    info.shortcut_error ? "bad" : "",
  );
  add(
    "WebGPU",
    gpu.supported ? `available: ${gpu.adapter}` : `not available: ${gpu.adapter}`,
    gpu.supported ? "healthy" : "bad",
  );
  add("Secure context", gpu.secure ? "yes" : "no", gpu.secure ? "" : "bad");
  add("Webview", gpu.agent);
};

reveal.addEventListener("click", async () => {
  try {
    await invoke<void>("reveal_config");
    note.textContent = "Edit desktop.toml, then restart the app.";
  } catch (error) {
    note.textContent = errorText(error);
  }
});

docs.addEventListener("click", () => void invoke<void>("open_docs"));
back.addEventListener("click", () => void invoke<void>("open_dashboard"));

render().catch((error) => {
  note.textContent = errorText(error);
});
