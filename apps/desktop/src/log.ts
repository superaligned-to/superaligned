import { invoke, listen, need } from "./tauri.ts";

const out = need("out", HTMLPreElement);

const load = async () => {
  out.textContent = await invoke<string>("get_log");
};

void listen("log-update", load);

void load();
