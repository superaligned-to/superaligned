import { errorText, invoke, listen, need, type Recall } from "./tauri.ts";

const form = need("form", HTMLFormElement);
const input = need("prompt", HTMLInputElement);
const status = need("status", HTMLParagraphElement);
const context = need("context", HTMLPreElement);
const hits = need("hits", HTMLOListElement);
const copy = need("copy", HTMLButtonElement);

let current = "";

const clear = () => {
  status.textContent = "";
  context.textContent = "";
  context.hidden = true;
  hits.replaceChildren();
  copy.hidden = true;
  current = "";
};

const render = (result: Recall) => {
  clear();

  if (result.searched && result.abstained) {
    status.textContent = `Nothing close enough to inject (${result.abstained.similarity.toFixed(2)} below ${result.abstained.floor.toFixed(2)}). Showing search matches.`;
  } else if (result.searched) {
    status.textContent = "No packed context. Showing search matches.";
  } else {
    status.textContent = `${result.hits.length} memories packed into the context.`;
  }

  if (result.context) {
    context.textContent = result.context;
    context.hidden = false;
    current = result.context;
    copy.hidden = false;
  }

  for (const hit of result.hits) {
    const item = document.createElement("li");
    const id = document.createElement("code");
    const text = document.createElement("span");

    id.textContent = hit.id;
    text.textContent = hit.content;
    item.append(id, text);
    hits.append(item);
  }

  if (!result.context && result.hits.length === 0) {
    status.textContent = "Nothing found.";
  }
};

form.addEventListener("submit", async (event) => {
  event.preventDefault();
  status.textContent = "Searching...";

  try {
    render(await invoke<Recall>("quick_recall", { prompt: input.value }));
  } catch (error) {
    clear();
    status.textContent = errorText(error);
  }
});

copy.addEventListener("click", async () => {
  await navigator.clipboard.writeText(current);
  copy.textContent = "Copied";
  setTimeout(() => {
    copy.textContent = "Copy context";
  }, 1200);
});

document.addEventListener("keydown", (event) => {
  if (event.key === "Escape") {
    void invoke<void>("hide_recall");
  }
});

const focus = () => {
  input.focus();
  input.select();
};

void listen("recall-open", focus);

focus();
