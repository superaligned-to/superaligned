# Superaligned for Claude Code

Gives Claude Code the same memory as your other AI tools. Tell it something once, and Codex or Cursor knows it too.

## Install

Install Superaligned on your machine:

```bash
curl -fsSL https://raw.githubusercontent.com/superaligned-to/superaligned/main/install.sh | sh
superaligned init && superaligned service install
```

Then, in Claude Code:

```text
/plugin marketplace add superaligned-to/superaligned
/plugin install superaligned@superaligned
```

If you ran `superaligned connect claude-code` before, you don't need this plugin. That command also saves and looks up memories automatically with hooks. This plugin only adds the memory tools and tells Claude when to use them.

## Settings

It connects to `http://127.0.0.1:8787`. For Personal Cloud, set `SUPERALIGNED_URL=https://app.superaligned.to` before you start Claude Code, then sign in with `/mcp`.

## What it sends

What Claude looks up and saves goes to the Superaligned server above, which is your own machine by default. The plugin has no hooks, no scripts and no telemetry.
