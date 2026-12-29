# Superaligned for Personal Cloud

Gives Claude and your other AI tools the same memory. Tell Claude something once, and Codex or Cursor knows it too.

You need a Personal Cloud plan from [superaligned.to](https://superaligned.to). To run Superaligned on your own machine for free, use the [local plugin](https://github.com/superaligned-to/superaligned/tree/main/plugins/superaligned).

## What it does

- Looks up your decisions, preferences and how you do things, when they matter for your question.
- Saves what you tell it that will still matter later.
- Replaces a memory when something changes.

## Start

Add the plugin, then sign in to Superaligned when asked. Try: "Remember that we send the newsletter on Tuesdays."

## What it sends

What Claude looks up and saves goes to your Personal Cloud at `platform.superaligned.to`. You can see, correct, export and erase everything. The plugin has no hooks, no scripts and no telemetry. See the [privacy policy](https://superaligned.to/privacy).

## ChatGPT and Codex

`plugin.json` and `mcp.json` are the same plugin for ChatGPT and Codex, with the listing text and the review examples. It connects to `https://platform.superaligned.to/mcp/chat`, which has five tools: `recall`, `list`, `remember`, `correct` and `forget`. To build the ZIP for <https://platform.openai.com/plugins>, run this here:

```bash
zip -r superaligned-cloud.zip plugin.json mcp.json assets skills
```
