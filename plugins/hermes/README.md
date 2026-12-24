# Superaligned for Hermes

Gives Hermes the same memory as your other AI tools. Tell Claude Code or Codex something once, and Hermes knows it too.

## Install

You need Hermes 0.23.1 or newer, and Superaligned on your machine:

```bash
curl -fsSL https://raw.githubusercontent.com/superaligned-to/superaligned/main/install.sh | sh
superaligned init && superaligned service install
```

Then add the plugin:

```bash
hermes plugins install superaligned-to/superaligned/plugins/hermes --enable
hermes memory setup
```

Pick `superaligned` in the setup. The defaults work for a local install. With [Personal Cloud](https://superaligned.to), use `https://app.superaligned.to` as the url and add your token.

If you ran `superaligned connect hermes` before, run `superaligned disconnect hermes` first. Otherwise Hermes gets every memory twice.

## What it does

- Before each message, it looks for memories that fit and adds them.
- Hermes can look for more (`superaligned_recall`), save something (`superaligned_remember`) and replace something that is no longer true (`superaligned_correct`).
- Memories saved for one project only show up in that project. The project is the name of the git repository you are in.

## Settings

| Setting              | Default                 |                                               |
| -------------------- | ----------------------- | --------------------------------------------- |
| `url`                | `http://127.0.0.1:8787` | Where Superaligned runs                       |
| `graph`              | `default`               | Which memory to use                           |
| `SUPERALIGNED_TOKEN` | none                    | Only for Personal Cloud or a protected server |

All Hermes profiles use the same memory by default. To keep a profile separate, create a graph with `superaligned graph create work` and set `graph` to `work` in that profile.

## What it sends

- Your messages go to the Superaligned server you set, to find memories. By default that is your own machine. Greetings and slash commands are skipped.
- Things Hermes saves or corrects go there too, with the name of the git repository and the session id. Whole conversations are never uploaded.
- The memories it finds go to the model you use in Hermes.
- No telemetry, no other servers, no background process. If the server is down, Hermes keeps working without memories.
