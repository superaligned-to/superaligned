---

name: shared-memory
description: Use the memory shared with the user's other AI tools. Look things up before answering about past decisions, preferences or how something is done. Save what the user states that will matter later, and correct what changed. Also use it when Superaligned is not connected and needs setup.
---

# Shared memory

The `superaligned` tools give you a memory that lasts between sessions. The user's other AI tools read and write the same one.

## Use it

- **Before you answer** about a past decision, a preference or how something is done here, call `recall` with the question. If it is about one project or repository, pass its name.
- **When the user states something that will matter later**, call `remember` with one clear sentence that makes sense on its own. Add the project or repository name only if it matters just there.
- **When a memory is wrong or out of date**, call `correct` with its id and what is true now. Don't save a second memory that disagrees with the first.
- Never save passwords, keys or other secrets, and don't save things that only matter for the current task.

## If the tools are missing

Superaligned is probably not installed or not running. Check with `superaligned status`. If the command does not exist, ask the user before you install it:

```bash
curl -fsSL https://raw.githubusercontent.com/superaligned-to/superaligned/main/install.sh | sh
superaligned init
superaligned service install
```

Then ask the user to reconnect the MCP server or restart this tool.
