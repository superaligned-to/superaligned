# Superaligned plugin

Gives your AI tools the same memory. Tell Claude Code something once, and Codex or Cursor knows it too.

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

Other tools that support [Agent Plugins](https://agent-plugins.org) can install this folder: `plugins/superaligned`.

If you ran `superaligned connect` for a tool, you don't need the plugin there. That command also saves and looks up memories automatically with hooks. This plugin only adds the memory tools and tells the model when to use them.

## Settings

It connects to `http://127.0.0.1:8787`. For [Personal Cloud](https://superaligned.to), change the address to `https://app.superaligned.to/mcp?tools=core` in the plugin settings, then sign in with `/mcp`.

## What it sends

What your tool looks up and saves goes to the Superaligned server above, which is your own machine by default. The plugin has no hooks, no scripts and no telemetry.
