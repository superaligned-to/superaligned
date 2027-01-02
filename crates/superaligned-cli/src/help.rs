use crate::paint::Paint;

pub const WIDTH: usize = 80;
const COL: usize = 26;

const HELP_ROW: (&str, &str) = ("-h, --help", "Print help");
const CONFIG_ROW: (&str, &str) = ("--config <path>", "Config file path");
const URL_ROW: (&str, &str) = ("--url <url>", "Server base URL");
const JSON_ROW: (&str, &str) = ("--json", "Print machine-readable JSON");

pub type Rows = &'static [(&'static str, &'static str)];

pub struct Page {
    pub usage: &'static [&'static str],
    pub about: &'static str,
    pub sections: &'static [(&'static str, Rows)],
    pub note: Option<&'static str>,
    pub example: Option<&'static str>,
    pub footer: Option<&'static str>,
}

const TOP: &[(&str, Rows)] = &[
    (
        "Memory",
        &[
            ("recall <question>", "Ask your memory a question"),
            ("search <words>", "Find memories with these exact words"),
            ("remember <text>", "Store a memory"),
            ("correct <id> <text>", "Replace a memory that is wrong"),
            ("forget <id>", "Erase a memory for good"),
            ("list", "List memories, newest first"),
            ("show <id>", "Print a memory and what is linked to it"),
        ],
    ),
    (
        "Set up",
        &[
            ("init", "Set up memory on this computer or in the cloud"),
            ("login", "Sign in to Superaligned Cloud"),
            ("logout", "Sign out of Superaligned Cloud"),
            ("use [local|cloud]", "Choose where memories are kept"),
            ("connect <agent>", "Give an agent access to your memory"),
            ("disconnect <agent>", "Take that access away"),
            (
                "import <source>",
                "Bring in memories from other programs or a file",
            ),
            ("export", "Write your memories to a file"),
        ],
    ),
    (
        "Look after",
        &[
            ("status", "Show what is running and where memories are kept"),
            ("doctor", "Find and fix problems"),
            ("update", "Install the newest version"),
            ("start", "Run Superaligned in the background"),
            ("stop", "Stop it"),
            ("tidy", "Join repeats and clean up"),
            ("config", "Show and change settings"),
        ],
    ),
    (
        "More",
        &[
            ("graph", "Keep separate memories, for example per customer"),
            ("playbook", "See and manage saved steps that worked"),
        ],
    ),
];

const TOP_FOOT: &str = "Run `superaligned <command> --help` for a command's options.";

pub fn wrap(s: &str, width: usize) -> Vec<String> {
    let mut out: Vec<String> = Vec::new();
    for word in s.split_whitespace() {
        match out.last_mut() {
            Some(line) if line.chars().count() + 1 + word.chars().count() <= width => {
                line.push(' ');
                line.push_str(word);
            }
            _ => out.push(word.to_owned()),
        }
    }
    out
}

fn push_rows(out: &mut Vec<String>, p: Paint, rows: &[(&str, &str)]) {
    let desc_width = WIDTH.saturating_sub(COL).max(20);
    for (left, desc) in rows {
        let used = 2 + left.chars().count();
        if used < COL {
            let pad = " ".repeat(COL - used);
            let mut it = wrap(desc, desc_width).into_iter();
            let first = it.next().unwrap_or_default();
            if first.is_empty() {
                out.push(format!("  {}", p.bold(left)));
            } else {
                out.push(format!("  {}{pad}{first}", p.bold(left)));
            }
            for cont in it {
                out.push(format!("{}{cont}", " ".repeat(COL)));
            }
        } else if used + 1 + desc.chars().count() <= WIDTH {
            if desc.is_empty() {
                out.push(format!("  {}", p.bold(left)));
            } else {
                out.push(format!("  {} {desc}", p.bold(left)));
            }
        } else {
            out.push(format!("  {}", p.bold(left)));
            for cont in wrap(desc, desc_width) {
                out.push(format!("{}{cont}", " ".repeat(COL)));
            }
        }
    }
}

fn push_section(out: &mut Vec<String>, p: Paint, title: &str, rows: &[(&str, &str)]) {
    out.push(String::new());
    out.push(p.bold(&format!("{title}:")));
    push_rows(out, p, rows);
}

#[must_use]
pub fn top_with(p: Paint, ver: &str) -> Vec<String> {
    let mut out = vec![
        format!("superaligned {ver}"),
        "memory for your AI agents".to_owned(),
        String::new(),
        p.bold("Usage:"),
        "  superaligned <command> [options]".to_owned(),
    ];
    for (title, rows) in TOP {
        push_section(&mut out, p, title, rows);
    }
    out.push(String::new());
    out.push(TOP_FOOT.to_owned());
    out
}

#[must_use]
pub fn top(ver: &str) -> Vec<String> {
    top_with(Paint::stdout(), ver)
}

#[must_use]
pub fn render_page_with(p: Paint, pg: &Page) -> Vec<String> {
    let mut out = vec![p.bold("Usage:")];
    for u in pg.usage {
        let u = u.strip_prefix("usage: ").unwrap_or(u);
        let u = u.strip_prefix("superaligned ").unwrap_or(u);
        out.push(format!("  superaligned {u}"));
    }
    if !pg.about.is_empty() {
        out.push(String::new());
        out.extend(wrap(pg.about, WIDTH));
    }
    for (title, rows) in pg.sections {
        push_section(&mut out, p, title, rows);
    }
    if let Some(note) = pg.note {
        out.push(String::new());
        out.push(p.bold("Note:"));
        for line in wrap(note, WIDTH.saturating_sub(2)) {
            out.push(format!("  {line}"));
        }
    }
    if let Some(example) = pg.example {
        out.push(String::new());
        out.push(p.bold("Example:"));
        for line in example.lines() {
            out.push(format!("  {line}"));
        }
    }
    if let Some(footer) = pg.footer {
        out.push(String::new());
        out.push(footer.to_owned());
    }
    out
}

#[must_use]
pub fn render_page(pg: &Page) -> Vec<String> {
    render_page_with(Paint::stdout(), pg)
}

#[must_use]
pub fn render_dynamic_page_with(
    p: Paint,
    usage_lines: &[String],
    about: &str,
    options: &[(String, String)],
    note: Option<&str>,
    example: Option<&str>,
) -> Vec<String> {
    let mut out = vec![p.bold("Usage:")];
    for u in usage_lines {
        let u = u.strip_prefix("usage: ").unwrap_or(u);
        let u = u.strip_prefix("superaligned ").unwrap_or(u);
        out.push(format!("  superaligned {u}"));
    }
    if !about.is_empty() {
        out.push(String::new());
        out.extend(wrap(about, WIDTH));
    }
    if !options.is_empty() {
        let borrowed: Vec<(&str, &str)> = options
            .iter()
            .map(|(l, r)| (l.as_str(), r.as_str()))
            .collect();
        push_section(&mut out, p, "Options", &borrowed);
    }
    if let Some(note) = note {
        out.push(String::new());
        out.push(p.bold("Note:"));
        for line in wrap(note, WIDTH.saturating_sub(2)) {
            out.push(format!("  {line}"));
        }
    }
    if let Some(example) = example {
        out.push(String::new());
        out.push(p.bold("Example:"));
        out.push(format!("  {example}"));
    }
    out
}

#[must_use]
pub fn render_dynamic_page(
    usage_lines: &[String],
    about: &str,
    options: &[(String, String)],
    note: Option<&str>,
    example: Option<&str>,
) -> Vec<String> {
    render_dynamic_page_with(Paint::stdout(), usage_lines, about, options, note, example)
}

#[must_use]
pub fn page(topic: &str) -> Option<Page> {
    Some(match topic {
        "search" | "memory search" => Page {
            usage: &["search <words> [options]"],
            about: "Find memories that contain these exact words. To ask in your own words, use `superaligned recall`.",
            sections: &[(
                "Options",
                &[
                    ("--limit <n>", "Most hits to print (default: 10)"),
                    ("--offset <n>", "Skip the first hits (default: 0)"),
                    ("--all", "Print all hits"),
                    ("--graph <name>", "Which graph (default: the active one)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned search \"coolify deploy\" --limit 5"),
            footer: None,
        },
        "remember" | "memory add" => Page {
            usage: &["remember <text|@file|-> [options]"],
            about: "Store a memory.",
            sections: &[(
                "Options",
                &[
                    (
                        "--type <type>",
                        "Kind of memory, e.g. decision (default: fact)",
                    ),
                    (
                        "--about <entity>",
                        "Who or what it is about, e.g. person:alice",
                    ),
                    ("--project <name>", "Project it belongs to"),
                    ("--tag <tag>", "Add a tag (repeatable)"),
                    ("--tags <a,b,c>", "Add several tags"),
                    ("--valid-at <iso>", "Date from which it is true"),
                    ("--observed-at <iso>", "Date you learned it"),
                    ("--session <key>", "Conversation it comes from"),
                    (
                        "--source <text|url>",
                        "Quote or link that proves it (repeatable)",
                    ),
                    (
                        "--link <kind>:<id>",
                        "Link to a memory, e.g. supports:mem-1 (repeatable)",
                    ),
                    ("--rel <type>:<id>", "Link to any other node (repeatable)"),
                    ("--attr <k>=<v>", "Extra detail as key=value (repeatable)"),
                    (
                        "--replace-same",
                        "Replace older memories with the same entity and details",
                    ),
                    (
                        "--if-absent",
                        "Do nothing if the same text is already stored",
                    ),
                    (
                        "--idempotency-key <k>",
                        "Key that makes a repeat of this command safe",
                    ),
                    ("--graph <name>", "Which graph (default: the active one)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: Some("Use - to read the text from stdin and @path to read it from a file."),
            example: Some(
                "superaligned remember \"Orbit deploys via Coolify\" \\\n  --type decision --about project:orbit --project superaligned",
            ),
            footer: None,
        },
        "correct" | "memory correct" => Page {
            usage: &["correct <id> <new text|@file|-> [options]"],
            about: "Replace a memory that is wrong or out of date. The old one stays in the history: `superaligned list --replaced` shows both.",
            sections: &[(
                "Options",
                &[
                    (
                        "--type <type>",
                        "Kind of the new memory (default: as before)",
                    ),
                    (
                        "--about <entity>",
                        "Who or what it is about (default: as before)",
                    ),
                    (
                        "--project <name>",
                        "Project it belongs to (default: as before)",
                    ),
                    ("--reason <text>", "Why the old one is wrong"),
                    ("--keep-old", "Keep the old memory active too"),
                    ("--graph <name>", "Which graph (default: the active one)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned correct mem-old \"Orbit now deploys on Fly.io\""),
            footer: None,
        },
        "forget" | "memory forget" => Page {
            usage: &["forget <id> [options]"],
            about: "Erase a memory for good, with its links and its history. In a terminal it asks first.",
            sections: &[(
                "Options",
                &[
                    ("--yes", "Do not ask"),
                    ("--graph <name>", "Which graph (default: the active one)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: Some(
                "This cannot be undone. To replace a memory and keep its history, use `superaligned correct`.",
            ),
            example: Some("superaligned forget mem-abc123"),
            footer: None,
        },
        "list" | "memory list" | "memory replaced" => Page {
            usage: &["list [options]", "list --replaced [options]"],
            about: "List memories, newest first.",
            sections: &[(
                "Options",
                &[
                    ("--type <type>", "Only this kind of memory, e.g. decision"),
                    (
                        "--about <entity>",
                        "Only memories about this, e.g. person:alice",
                    ),
                    ("--project <name>", "Only this project"),
                    ("--limit <n>", "Most memories to print (default: 20)"),
                    ("--offset <n>", "Skip the first memories (default: 0)"),
                    ("--all", "Print all memories"),
                    (
                        "--replaced",
                        "Show replaced memories: old text, new text and why",
                    ),
                    (
                        "--days <n>",
                        "With --replaced: how many days back (default: 7)",
                    ),
                    ("--graph <name>", "Which graph (default: the active one)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned list --project superaligned --limit 10"),
            footer: None,
        },
        "show" | "memory get" | "memory neighbors" => Page {
            usage: &["show <id> [options]", "show <id> --related [options]"],
            about: "Print one memory, or what is linked to it.",
            sections: &[(
                "Options",
                &[
                    ("--related", "Show what is linked to it"),
                    ("--hops <n>", "With --related: how many steps to follow"),
                    ("--limit <n>", "With --related: most results to print"),
                    (
                        "--direction <dir>",
                        "With --related: outgoing, incoming or both (default)",
                    ),
                    ("--graph <name>", "Which graph (default: the active one)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned show mem-abc123 --related"),
            footer: None,
        },
        "init" => Page {
            usage: &["init [options]", "init --cloud [options]"],
            about: "Set up memory for your agents. In a terminal it asks where memories are kept: on this computer or in Superaligned Cloud. With options it asks nothing: --yes keeps them here, --cloud --yes in the cloud.",
            sections: &[(
                "Options",
                &[
                    ("--yes", "Use the defaults and ask nothing"),
                    ("--cloud", "Keep memories in Superaligned Cloud"),
                    ("--url <url>", "With --cloud: server URL"),
                    ("--token <token>", "With --cloud: API token"),
                    (
                        "--token-stdin",
                        "With --cloud: read the API token from stdin",
                    ),
                    ("--no-browser", "With --cloud: print the sign-in link only"),
                    (
                        "--no-service",
                        "With --cloud: do not start the background service",
                    ),
                    (
                        "--connect",
                        "Also connect the agents found on this computer",
                    ),
                    ("--no-connect", "With --cloud: do not connect agents"),
                    ("--no-rules", "Do not write rule files for the agents"),
                    ("--force", "Overwrite an existing config file"),
                    ("--docker", "Run PostgreSQL in a Docker container"),
                    ("--database-url <url>", "Use your own PostgreSQL database"),
                    (
                        "--provider <name>",
                        "Who does the learning: anthropic, openai, gemini-api, openrouter, ollama, lm-studio, cloud, claude-code, codex, opencode, antigravity, pi, plasma, cursor, amp, goose, copilot",
                    ),
                    ("--llm-base-url <url>", "URL of an OpenAI-compatible API"),
                    ("--llm-model <model>", "Model used for learning"),
                    ("--llm-api-key <key>", "API key for that model"),
                    (
                        "--embeddings <mode>",
                        "Search by meaning: off (default), ollama or openai",
                    ),
                    (
                        "--embeddings-url <url>",
                        "URL of an OpenAI-compatible embeddings API",
                    ),
                    (
                        "--embeddings-model <m>",
                        "Embeddings model (default: qwen3-embedding:0.6b)",
                    ),
                    ("--embeddings-dimensions <n>", "Vector size (16-4096)"),
                    (
                        "--embeddings-api-key <key>",
                        "API key for the embeddings API",
                    ),
                    ("--config <path>", "Config file to write"),
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned init --yes --provider opencode"),
            footer: None,
        },
        "login" => Page {
            usage: &["login [options]"],
            about: "Sign in to Superaligned Cloud in the browser. Without a browser, or over SSH, it shows a link and a code that you can approve on any device.",
            sections: &[(
                "Options",
                &[
                    (
                        "--url <url>",
                        "Server URL (default: https://platform.superaligned.to)",
                    ),
                    ("--token <token>", "Sign in with an API token"),
                    ("--token-stdin", "Read the API token from stdin"),
                    ("--name <label>", "Name of this device in your account"),
                    ("--graph <name>", "Graph to use after signing in"),
                    ("--no-browser", "Print the sign-in link only"),
                    HELP_ROW,
                ],
            )],
            note: Some(
                "The session is kept in ~/.superaligned/cloud.json, readable only by you, and renews itself. In CI use --token or --token-stdin.",
            ),
            example: Some("superaligned login"),
            footer: None,
        },
        "logout" => Page {
            usage: &["logout"],
            about: "Sign out of Superaligned Cloud on this computer and on the server, and disconnect the agents that used it. If memory is also set up on this computer, that is used from then on.",
            sections: &[("Options", &[HELP_ROW])],
            note: Some("Nothing stored on this computer is deleted."),
            example: Some("superaligned logout"),
            footer: None,
        },
        "use" => Page {
            usage: &[
                "use [--json]",
                "use local [--all] [--json]",
                "use cloud [--copy] [--url <url>] [--all] [--json]",
            ],
            about: "Show where memories are kept, or switch between this computer (local) and Superaligned Cloud (cloud). Connected agents move along.",
            sections: &[(
                "Options",
                &[
                    (
                        "--copy",
                        "With cloud: copy the memories on this computer there first",
                    ),
                    ("--url <url>", "With cloud: server URL"),
                    ("--token <token>", "With cloud: API token"),
                    ("--token-stdin", "With cloud: read the API token from stdin"),
                    ("--no-browser", "Print the sign-in link only"),
                    (
                        "--all",
                        "Connect every agent found, not only connected ones",
                    ),
                    JSON_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: Some(
                "Copying keeps the memories on this computer. Switching to local keeps you signed in.",
            ),
            example: Some("superaligned use cloud --copy"),
            footer: None,
        },
        "connect" | "install" => Page {
            usage: &[
                "connect <agent> [options]",
                "connect --all | --list [--json]",
            ],
            about: "Give an agent access to your memory: adds the memory tools, the hooks that add and save memories, and a short rules file.",
            sections: &[(
                "Options",
                &[
                    ("--all", "Connect every agent found"),
                    ("--list", "Show all agents and whether they are connected"),
                    ("--json", "With --list: print JSON"),
                    ("--tools-only", "Add the memory tools, no hooks"),
                    ("--no-rules", "Do not write the rules file"),
                    ("--remote-oauth", "Use direct HTTP + OAuth for cloud"),
                    ("--dry-run", "Show the changes, write nothing"),
                    URL_ROW,
                    ("--aclp-url <url>", "URL of the background worker"),
                    (
                        "--server-name <name>",
                        "Name of the entry (default: superaligned)",
                    ),
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: Some(
                "With Superaligned Cloud no token is written: agents go through `superaligned mcp <agent>` using your `superaligned login` session (or direct HTTP + OAuth with --remote-oauth). For your own server SUPERALIGNED_TOKEN is written as a header.",
            ),
            example: Some("superaligned connect --all"),
            footer: None,
        },
        "disconnect" => Page {
            usage: &["disconnect <agent|--all> [options]"],
            about: "Remove the memory tools, the hooks and the rules file from an agent. Your memories stay.",
            sections: &[(
                "Options",
                &[
                    ("--all", "Disconnect every connected agent"),
                    ("--dry-run", "Show the changes, write nothing"),
                    (
                        "--server-name <name>",
                        "Name of the entry (default: superaligned)",
                    ),
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned disconnect cursor"),
            footer: None,
        },
        "import" => Page {
            usage: &[
                "import <source> [path...] [options]",
                "import <file>... [options]",
            ],
            about: "Bring in memories and notes from other programs, or a pack file written by `superaligned export --pack`.",
            sections: &[
                (
                    "Sources",
                    &[
                        ("openclaw", "OpenClaw memory files and conversations"),
                        (
                            "claude-memory",
                            "Memory that Claude Code keeps on this computer",
                        ),
                        ("chatgpt <file>", "ChatGPT data export (conversations.json)"),
                        ("claude <file>", "Claude data export (conversations.json)"),
                        ("obsidian <dir>", "Obsidian vault"),
                        ("claude-md", "CLAUDE.md files of this project and your home"),
                        ("agents-md", "AGENTS.md files of this project and your home"),
                        ("cursor-rules", "Cursor rules of this project"),
                        ("skill-md", "SKILL.md files in skills or .agents/skills"),
                        ("<file>...", "Markdown or text files"),
                        ("<file>.sapack.json", "Pack file"),
                    ],
                ),
                (
                    "Options",
                    &[
                        ("--dry-run", "Show what would be imported, write nothing"),
                        ("--graph <name>", "Which graph (default: the active one)"),
                        ("--dir <path>", "OpenClaw folder (default: ~/.openclaw)"),
                        ("--agent <id>", "Only this OpenClaw agent"),
                        ("--include-groups", "Also import OpenClaw group chats"),
                        ("--no-model", "Store the text as it is, without a model"),
                        ("--concurrency <n>", "How many items at once"),
                        (
                            "--reset-checkpoint",
                            "Import again what was already imported",
                        ),
                        (
                            "--remove-personal-data",
                            "Pack file: ask the server to remove personal data",
                        ),
                        JSON_ROW,
                        URL_ROW,
                        CONFIG_ROW,
                        HELP_ROW,
                    ],
                ),
            ],
            note: None,
            example: Some("superaligned import chatgpt ~/Downloads/conversations.json --dry-run"),
            footer: None,
        },
        "export" => Page {
            usage: &[
                "export [--format markdown|jsonl] [--out <file>] [options]",
                "export --pack --out <file.sapack.json> [options]",
            ],
            about: "Write your memories to a file. A pack file keeps everything, with a checksum, and `superaligned import` reads it again.",
            sections: &[(
                "Options",
                &[
                    ("--format <format>", "markdown (default) or jsonl"),
                    ("--out <file>", "File to write (default: print)"),
                    ("--pack", "Write a pack file"),
                    ("--name <label>", "With --pack: name of the pack"),
                    (
                        "--include-candidates",
                        "With --pack: also memories not yet confirmed",
                    ),
                    ("--include-history", "With --pack: also replaced memories"),
                    ("--graph <name>", "Which graph (default: the active one)"),
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned export --pack --out memories.sapack.json"),
            footer: None,
        },
        "status" | "worker status" | "worker logs" => Page {
            usage: &["status [options]", "status --logs [--lines <n> | --all]"],
            about: "Show where memories are kept, whether you are signed in, and whether the server and the background service run.",
            sections: &[(
                "Options",
                &[
                    ("--logs", "Print the log of the background worker"),
                    ("--verbose", "Show chronically ignored memories"),
                    ("--lines <n>", "With --logs: how many lines (default: 50)"),
                    ("--all", "With --logs: print the whole log"),
                    URL_ROW,
                    JSON_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned status"),
            footer: None,
        },
        "doctor" | "worker check" | "worker retry" => Page {
            usage: &["doctor [--fix] [--json]", "doctor --retry"],
            about: "Check the database, the server, the background service, the model used for learning and the connected agents.",
            sections: &[(
                "Options",
                &[
                    (
                        "--fix",
                        "Repair stale rules, missing MCP entries, hook configs, and database schema",
                    ),
                    JSON_ROW,
                    ("--retry", "Try conversations again that could not be saved"),
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned doctor"),
            footer: None,
        },
        "update" => Page {
            usage: &["update [options]"],
            about: "Install the newest version of Superaligned.",
            sections: &[(
                "Options",
                &[
                    ("--check", "Only look whether there is a newer version"),
                    ("--version <tag>", "Install this version"),
                    (
                        "--force",
                        "Install even if it is up to date or managed elsewhere",
                    ),
                    ("--no-restart", "Do not restart the background service"),
                    JSON_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned update --check"),
            footer: None,
        },
        "start" => Page {
            usage: &["start [options]"],
            about: "Run Superaligned in the background, now and after each login. With Superaligned Cloud this runs only the worker, which saves and adds memories.",
            sections: &[(
                "Options",
                &[
                    ("--again", "Restart it"),
                    ("--here", "Run the server in this terminal instead"),
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned start"),
            footer: None,
        },
        "stop" => Page {
            usage: &["stop [options]"],
            about: "Stop Superaligned in the background.",
            sections: &[(
                "Options",
                &[
                    (
                        "--remove",
                        "Also remove it, so that it does not start again",
                    ),
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned stop"),
            footer: None,
        },
        "tidy" | "consolidate" | "graph gc" | "playbooks duplicates" | "playbooks merge" => Page {
            usage: &["tidy [options]", "tidy --merge <keep-id> <duplicate-id>"],
            about: "Clean up your memory: confirm what was learned more than once, join repeats, pause what is out of date, erase leftovers and join playbooks that are the same.",
            sections: &[(
                "Options",
                &[
                    ("--dry-run", "Show what would change, change nothing"),
                    ("--yes", "Erase leftovers without asking"),
                    ("--merge", "Join one playbook into another"),
                    (
                        "--limit <n>",
                        "Most changes in one run (1-1000, default: 100)",
                    ),
                    ("--graph <name>", "Which graph (default: the active one)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: Some(
                "Leftovers are erased only after a yes or with --yes. Playbooks that are the same are joined in every run, others only after a yes or with --merge.",
            ),
            example: Some("superaligned tidy --dry-run"),
            footer: None,
        },
        "config" => Page {
            usage: &[
                "config [show] [--all] [--json]",
                "config enable|disable <setting> [--restart]",
                "config set <setting> <value> [--restart]",
                "config reset <setting> [--restart]",
                "config learning [options]",
                "config embeddings [status|setup|backfill|rebuild|clear]",
                "config provider [list|show|add|update|test|set-default]",
            ],
            about: "Show and change settings.",
            sections: &[
                (
                    "Settings",
                    &[
                        (
                            "helper-model",
                            "A second model picks the memories an agent gets",
                        ),
                        (
                            "during-work",
                            "Add memories while an agent works, not only at the start",
                        ),
                        (
                            "session-instructions",
                            "Short introduction at the start of a session",
                        ),
                        (
                            "session-rules",
                            "Your saved rules at the start of a session",
                        ),
                        (
                            "no-repeats",
                            "Do not add the same memory twice in a session",
                        ),
                        (
                            "this-project-only",
                            "Only add memories of the current project",
                        ),
                        ("match-strength", "How well a memory must fit, 0 to 1"),
                        ("inject-max-items", "Most memories to add at once"),
                        ("default-graph", "Graph used when none is named"),
                        ("embeddings", "Search by meaning, not only by words"),
                        ("learning", "Learn from conversations"),
                    ],
                ),
                (
                    "Commands",
                    &[
                        ("show", "Print the settings (--all: every setting)"),
                        ("enable, disable", "Turn a setting on or off"),
                        ("set, reset", "Change a value, or go back to the default"),
                        (
                            "learning",
                            "Choose the model that learns from conversations",
                        ),
                        ("embeddings", "Set up search by meaning"),
                        ("provider", "Set up models for Superaligned Desktop"),
                    ],
                ),
                (
                    "Options",
                    &[
                        JSON_ROW,
                        ("--restart", "Restart the background service after saving"),
                        ("--worker-config <path>", "Path of worker.toml"),
                        HELP_ROW,
                    ],
                ),
            ],
            note: None,
            example: Some("superaligned config enable helper-model --restart"),
            footer: Some("Run `superaligned config <command> --help` for more."),
        },
        "config show" => Page {
            usage: &["config show [options]"],
            about: "Print the settings a person changes most. Values from the environment are marked.",
            sections: &[(
                "Options",
                &[
                    ("--all", "Print every setting"),
                    JSON_ROW,
                    ("--worker-config <path>", "Path of worker.toml"),
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned config show --all"),
            footer: None,
        },
        "config enable" => Page {
            usage: &["config enable <setting> [--restart]"],
            about: "Turn a setting on.",
            sections: &[
                (
                    "Settings",
                    &[
                        ("learning", "Learn from conversations"),
                        (
                            "helper-model",
                            "A second model picks the memories an agent gets",
                        ),
                        ("during-work", "Add memories while an agent works"),
                        (
                            "session-instructions",
                            "Short introduction at the start of a session",
                        ),
                        (
                            "session-rules",
                            "Your saved rules at the start of a session",
                        ),
                        (
                            "no-repeats",
                            "Do not add the same memory twice in a session",
                        ),
                        (
                            "this-project-only",
                            "Only add memories of the current project",
                        ),
                        ("match-strength", "Leave out memories that do not fit well"),
                        ("dm-in-groups", "Use direct messages in group chats"),
                        ("embeddings", "Search by meaning, not only by words"),
                        (
                            "learning-corrections",
                            "Learn at once when you correct an agent",
                        ),
                        (
                            "learning-confirm",
                            "Use a guess only after it was seen more than once",
                        ),
                        ("learning-tidy", "Clean up in the background"),
                        ("learning-fade", "Older memories count less over time"),
                    ],
                ),
                (
                    "Options",
                    &[
                        ("--restart", "Restart the background service after saving"),
                        ("--worker-config <path>", "Path of worker.toml"),
                        HELP_ROW,
                    ],
                ),
            ],
            note: None,
            example: Some("superaligned config enable during-work --restart"),
            footer: None,
        },
        "config disable" => Page {
            usage: &["config disable <setting> [--restart]"],
            about: "Turn a setting off.",
            sections: &[
                (
                    "Settings",
                    &[
                        ("learning", "Learn from conversations"),
                        (
                            "helper-model",
                            "A second model picks the memories an agent gets",
                        ),
                        ("during-work", "Add memories while an agent works"),
                        (
                            "session-instructions",
                            "Short introduction at the start of a session",
                        ),
                        (
                            "session-rules",
                            "Your saved rules at the start of a session",
                        ),
                        (
                            "no-repeats",
                            "Do not add the same memory twice in a session",
                        ),
                        (
                            "this-project-only",
                            "Only add memories of the current project",
                        ),
                        ("match-strength", "Leave out memories that do not fit well"),
                        ("dm-in-groups", "Use direct messages in group chats"),
                        ("embeddings", "Search by meaning, not only by words"),
                        (
                            "learning-corrections",
                            "Learn at once when you correct an agent",
                        ),
                        (
                            "learning-confirm",
                            "Use a guess only after it was seen more than once",
                        ),
                        ("learning-tidy", "Clean up in the background"),
                        ("learning-fade", "Older memories count less over time"),
                    ],
                ),
                (
                    "Options",
                    &[
                        ("--restart", "Restart the background service after saving"),
                        ("--worker-config <path>", "Path of worker.toml"),
                        HELP_ROW,
                    ],
                ),
            ],
            note: None,
            example: Some("superaligned config disable during-work --restart"),
            footer: None,
        },
        "config set" => Page {
            usage: &["config set <setting> <value> [--restart]"],
            about: "Change a setting.",
            sections: &[
                (
                    "Settings",
                    &[
                        ("match-strength", "How well a memory must fit, 0 to 1"),
                        ("inject-max-items", "Most memories to add at once"),
                        ("inject-max-tokens", "Most tokens to add at once"),
                        (
                            "inject-min-score",
                            "Lowest score for a memory to be added (0: any)",
                        ),
                        ("this-project-only", "true or false"),
                        ("during-work", "true or false"),
                        ("session-instructions", "true or false"),
                        ("session-rules", "true or false"),
                        ("no-repeats", "true or false"),
                        ("allow-dm-in-groups", "true or false"),
                        ("default-graph", "Graph used when none is named"),
                        ("helper-model", "off or on"),
                        (
                            "curator.base-url",
                            "Helper model: URL of an OpenAI-compatible API",
                        ),
                        ("curator.model", "Helper model: name"),
                        ("curator.api-key", "Helper model: API key"),
                        ("curator.timeout-ms", "Helper model: time limit in ms"),
                        ("curator.max-items", "Helper model: most memories per run"),
                        (
                            "curator.max-tokens",
                            "Helper model: most tokens to add at once",
                        ),
                        (
                            "curator.ttl-secs",
                            "Helper model: how long its choice is kept",
                        ),
                        (
                            "curator.min-interval-ms",
                            "Helper model: shortest time between runs",
                        ),
                        (
                            "curator.candidate-limit",
                            "Helper model: how many memories it looks at",
                        ),
                    ],
                ),
                (
                    "Options",
                    &[
                        ("--restart", "Restart the background service after saving"),
                        ("--worker-config <path>", "Path of worker.toml"),
                        HELP_ROW,
                    ],
                ),
            ],
            note: Some(
                "API keys are stored in a file that only you can read and are never printed.",
            ),
            example: Some("superaligned config set match-strength 0.5 --restart"),
            footer: None,
        },
        "config reset" => Page {
            usage: &["config reset <setting> [--restart]"],
            about: "Go back to the default of a setting.",
            sections: &[(
                "Options",
                &[
                    ("--restart", "Restart the background service after saving"),
                    ("--worker-config <path>", "Path of worker.toml"),
                    HELP_ROW,
                ],
            )],
            note: Some("Takes every name that `superaligned config set` takes."),
            example: Some("superaligned config reset match-strength"),
            footer: None,
        },
        "config learning" | "worker setup" => Page {
            usage: &["config learning [options]"],
            about: "Choose the model that learns from conversations. With memory in Superaligned Cloud, cloud is the recommended choice: finished sessions are sent there and learned with the AI provider connected in your account. With memory on this computer, choose an agent program, for example claude-code or codex.",
            sections: &[(
                "Options",
                &[
                    (
                        "--provider <name>",
                        "anthropic, openai, gemini-api, openrouter, ollama, lm-studio, cloud, passthrough, claude-code, codex, opencode, antigravity, pi, plasma, cursor, amp, goose, copilot",
                    ),
                    ("--llm-base-url <url>", "URL of an OpenAI-compatible API"),
                    ("--llm-model <model>", "Model name"),
                    ("--llm-api-key <key>", "API key for that model"),
                    ("--default-graph <name>", "Graph for what is learned"),
                    ("--helper-model <mode>", "Helper model: off, async or on"),
                    (
                        "--helper-model-base-url <url>",
                        "Helper model: URL of an OpenAI-compatible API",
                    ),
                    ("--helper-model-name <model>", "Helper model: name"),
                    ("--helper-model-api-key <key>", "Helper model: API key"),
                    (
                        "--helper-model-timeout-ms <ms>",
                        "Helper model: time limit in ms",
                    ),
                    (
                        "--allow-dm-in-groups",
                        "Use direct messages in group chats (=true|=false)",
                    ),
                    ("--inject-max-items <n>", "Most memories to add at once"),
                    ("--inject-max-tokens <n>", "Most tokens to add at once"),
                    (
                        "--match-strength <0..1>",
                        "How well a memory must fit (0: any)",
                    ),
                    ("--during-work", "Add memories during work (=true|=false)"),
                    (
                        "--session-instructions",
                        "Introduction at the start (=true|=false)",
                    ),
                    ("--session-rules", "Saved rules at the start (=true|=false)"),
                    ("--no-repeats", "No repeats in a session (=true|=false)"),
                    ("--this-project-only", "This project only (=true|=false)"),
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: Some(
                "The provider passthrough stores conversations as they are and learns nothing.",
            ),
            example: Some(
                "superaligned config learning --provider openai \\\n  --llm-base-url https://api.openai.com/v1 --llm-model gpt-6-luna",
            ),
            footer: None,
        },
        "config embeddings" | "embeddings" => Page {
            usage: &[
                "config embeddings [status] [--json]",
                "config embeddings setup [--mode off|ollama|openai] [options]",
                "config embeddings backfill|rebuild|clear",
            ],
            about: "Search by meaning, not only by words. This is optional: without it, recall uses words.",
            sections: &[
                (
                    "Commands",
                    &[
                        ("status", "Show whether it is on and how much is done"),
                        ("setup", "Choose the embeddings model"),
                        ("backfill", "Do the memories that are still missing"),
                        ("rebuild", "Do all memories again"),
                        ("clear", "Delete the stored vectors"),
                    ],
                ),
                (
                    "Options",
                    &[
                        ("--graph <name>", "Which graph (default: the active one)"),
                        URL_ROW,
                        JSON_ROW,
                        CONFIG_ROW,
                        HELP_ROW,
                    ],
                ),
            ],
            note: None,
            example: Some("superaligned config embeddings setup --mode ollama --restart"),
            footer: Some("Run `superaligned config embeddings <command> --help` for more."),
        },
        "embeddings status" => Page {
            usage: &["config embeddings status [options]"],
            about: "Show whether search by meaning is on, how many memories are done, the memory it takes and its speed.",
            sections: &[(
                "Options",
                &[
                    ("--graph <name>", "Which graph (default: the active one)"),
                    URL_ROW,
                    JSON_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned config embeddings status --json"),
            footer: None,
        },
        "embeddings setup" => Page {
            usage: &["config embeddings setup [--mode off|ollama|openai] [options]"],
            about: "Choose the embeddings model.",
            sections: &[(
                "Options",
                &[
                    ("--mode <mode>", "off, ollama (default) or openai"),
                    ("--base-url <url>", "URL of an OpenAI-compatible API"),
                    (
                        "--model <name>",
                        "Model name (default: qwen3-embedding:0.6b)",
                    ),
                    ("--dimensions <n>", "Vector size (16-4096)"),
                    ("--api-key <key>", "API key for that URL"),
                    ("--min-cosine <f>", "Lowest similarity that counts, 0 to 1"),
                    (
                        "--timeout-ms <n>",
                        "Time limit for a search in ms (10-60000)",
                    ),
                    ("--restart", "Restart the background service after saving"),
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned config embeddings setup --mode ollama --restart"),
            footer: None,
        },
        "embeddings backfill" => Page {
            usage: &["config embeddings backfill [options]"],
            about: "Start on the memories that have no vector yet.",
            sections: &[(
                "Options",
                &[
                    ("--graph <name>", "Which graph (default: the active one)"),
                    URL_ROW,
                    JSON_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned config embeddings backfill"),
            footer: None,
        },
        "embeddings rebuild" => Page {
            usage: &["config embeddings rebuild [options]"],
            about: "Delete all vectors and make them again with the current model.",
            sections: &[(
                "Options",
                &[
                    ("--graph <name>", "Which graph (default: the active one)"),
                    URL_ROW,
                    JSON_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned config embeddings rebuild"),
            footer: None,
        },
        "embeddings clear" => Page {
            usage: &["config embeddings clear [options]"],
            about: "Delete all vectors of a graph.",
            sections: &[(
                "Options",
                &[
                    ("--graph <name>", "Which graph (default: the active one)"),
                    URL_ROW,
                    JSON_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned config embeddings clear"),
            footer: None,
        },
        "config provider"
        | "config provider list"
        | "config provider show"
        | "config provider add"
        | "config provider update"
        | "config provider test"
        | "config provider set-default" => Page {
            usage: &[
                "config provider [list] [options]",
                "config provider show|set-default <id or name> [options]",
                "config provider add <name> --base-url <url> --model <model>",
                "config provider update <id or name> [options]",
                "config provider test [<id or name>] [options]",
            ],
            about: "Set up the model providers that chats in Superaligned Desktop can use. Needs Superaligned Desktop 0.2.20 or newer on this computer.",
            sections: &[
                (
                    "Commands",
                    &[
                        ("list", "Print all providers"),
                        ("show", "Print one provider"),
                        ("add", "Test a new provider and save it if it works"),
                        (
                            "update",
                            "Change a provider, with a test if the address, model, protocol or key changes",
                        ),
                        (
                            "test",
                            "Test a provider without saving. For a new one, give --base-url and --model",
                        ),
                        ("set-default", "Start new chats with this provider"),
                    ],
                ),
                (
                    "Options",
                    &[
                        ("--base-url <url>", "Address of the API"),
                        ("--model <model>", "Model name"),
                        (
                            "--protocol <protocol>",
                            "chat-completions (default for a new one), responses or messages",
                        ),
                        ("--name <name>", "New name (update)"),
                        ("--key-stdin", "Read the API key from stdin"),
                        (
                            "--key-env <name>",
                            "Read the API key from this environment variable",
                        ),
                        ("--no-key", "Use no API key and remove a saved one"),
                        ("--no-test", "Save without a test (add, update)"),
                        (
                            "--app <path>",
                            "Superaligned Desktop, if it is not in the usual place",
                        ),
                        JSON_ROW,
                        HELP_ROW,
                    ],
                ),
                (
                    "Exit codes",
                    &[
                        ("0", "Done"),
                        ("1", "Refused, test failed, time limit reached or stopped"),
                        ("2", "Wrong use"),
                        (
                            "3",
                            "Superaligned Desktop not found, too old, or an AppImage that is closed",
                        ),
                    ],
                ),
            ],
            note: Some(
                "There is no option that takes the API key itself, because other programs can read the options of a command. In a terminal on macOS and Linux, `add` asks for it. The key is saved on this computer only and is never printed.",
            ),
            example: Some("superaligned config provider update Work --key-env WORK_API_KEY"),
            footer: None,
        },
        "serve" => Page {
            usage: &["start --here [--config <path>]"],
            about: "Run the Superaligned server in this terminal.",
            sections: &[("Options", &[CONFIG_ROW, HELP_ROW])],
            note: None,
            example: Some("superaligned start --here"),
            footer: None,
        },
        "service" => Page {
            usage: &["service <install|uninstall|start|stop|restart|status> [options]"],
            about: "Old name. Use `superaligned start`, `superaligned stop` and `superaligned status`.",
            sections: &[
                (
                    "Commands",
                    &[
                        ("install, start", "Now `superaligned start`"),
                        ("restart", "Now `superaligned start --again`"),
                        ("stop", "Now `superaligned stop`"),
                        ("uninstall", "Now `superaligned stop --remove`"),
                        ("status", "Now `superaligned status`"),
                    ],
                ),
                ("Options", &[CONFIG_ROW, HELP_ROW]),
            ],
            note: None,
            example: Some("superaligned start"),
            footer: None,
        },
        "worker" => Page {
            usage: &["worker <status|setup|check|logs|retry> [options]"],
            about: "Old name. Use `superaligned status`, `superaligned doctor` and `superaligned config learning`.",
            sections: &[
                (
                    "Commands",
                    &[
                        ("status", "Now `superaligned status`"),
                        ("setup", "Now `superaligned config learning`"),
                        ("check", "Now `superaligned doctor`"),
                        ("logs", "Now `superaligned status --logs`"),
                        ("retry", "Now `superaligned doctor --retry`"),
                    ],
                ),
                ("Options", &[CONFIG_ROW, HELP_ROW]),
            ],
            note: None,
            example: Some("superaligned status"),
            footer: None,
        },
        "mcp" => Page {
            usage: &["mcp [agent] [options]"],
            about: "Connect an agent that speaks MCP over stdio to your memory. Agents start this themselves.",
            sections: &[("Options", &[URL_ROW, CONFIG_ROW, HELP_ROW])],
            note: Some("With Superaligned Cloud it uses your `superaligned login` session."),
            example: Some("superaligned mcp"),
            footer: None,
        },
        "hook" => Page {
            usage: &["hook <agent> <event>"],
            about: "Run a hook of an agent, with the event as JSON on stdin. Agents start this themselves.",
            sections: &[("Options", &[HELP_ROW])],
            note: None,
            example: None,
            footer: None,
        },
        "memory" => Page {
            usage: &["memory <action> [arguments] [options]"],
            about: "Old name. The daily actions are commands of their own now, for example `superaligned list`. These remain here:",
            sections: &[
                (
                    "Commands",
                    &[
                        ("update <id>", "Change details of a memory or add links"),
                        ("link <from> <kind> <to>", "Link two memories"),
                        ("retract <id>", "Hide a memory and keep its history"),
                        ("restore <old_id>", "Bring back a memory that was replaced"),
                    ],
                ),
                ("Options", &[HELP_ROW]),
            ],
            note: None,
            example: Some("superaligned memory restore mem-old"),
            footer: Some("Run `superaligned memory <action> --help` for an action's options."),
        },
        "memory restore" => Page {
            usage: &["memory restore <old_id> [options]"],
            about: "Bring back a memory that was replaced. Its text becomes a new memory, which replaces the current version. The history stays.",
            sections: &[(
                "Options",
                &[
                    ("--graph <name>", "Which graph (default: the active one)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned memory restore mem-old"),
            footer: None,
        },
        "memory update" => Page {
            usage: &["memory update <id> [options]"],
            about: "Change details of a memory or add links.",
            sections: &[(
                "Options",
                &[
                    ("--attr <k>=<v>", "Set a detail (repeatable)"),
                    ("--unset <key>", "Remove a detail (repeatable)"),
                    (
                        "--link <kind>:<id>",
                        "Link to a memory, e.g. supports:mem-2 (repeatable)",
                    ),
                    ("--graph <name>", "Which graph (default: the active one)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: Some(
                "Needs at least one --attr, --unset or --link. To change the text, use `superaligned correct`.",
            ),
            example: Some("superaligned memory update mem-abc123 --attr owner=ada --unset draft"),
            footer: None,
        },
        "memory retract" => Page {
            usage: &["memory retract <id> [options]"],
            about: "Hide a memory and keep its history. To erase it, use `superaligned forget`.",
            sections: &[(
                "Options",
                &[
                    ("--reason <text>", "Why it is hidden"),
                    ("--graph <name>", "Which graph (default: the active one)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned memory retract mem-abc123 --reason \"outdated\""),
            footer: None,
        },
        "memory link" => Page {
            usage: &["memory link <from_id> <kind> <to_id> [options]"],
            about: "Link two memories.",
            sections: &[(
                "Options",
                &[
                    ("--graph <name>", "Which graph (default: the active one)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned memory link mem-1 supports mem-2"),
            footer: None,
        },
        "entity" => Page {
            usage: &["entity <action> [arguments] [options]"],
            about: "Create, inspect, list, link, and close graph entity nodes without raw JSON.",
            sections: &[
                (
                    "Commands",
                    &[
                        ("add <type> <name>", "Add a typed entity node"),
                        ("get <id>", "Inspect an entity node by id"),
                        ("list", "List entity nodes (optionally by --type)"),
                        (
                            "link <from> <rel> <to>",
                            "Add a typed edge between two entities",
                        ),
                        ("close <id>", "Close an entity node"),
                    ],
                ),
                ("Options", &[HELP_ROW]),
            ],
            note: None,
            example: Some("superaligned entity add tool postgres --attr port=5432"),
            footer: Some("Run `superaligned entity <action> --help` for an action's options."),
        },
        "entity add" => Page {
            usage: &["entity add <type> <name> [options]"],
            about: "Add a typed entity node with optional scalar properties.",
            sections: &[(
                "Options",
                &[
                    (
                        "--attr <k>=<v>",
                        "Node property key=value; parses bool/num/string (repeatable)",
                    ),
                    ("--valid-at <iso>", "ISO-8601 validity start timestamp"),
                    ("--invalid-at <iso>", "ISO-8601 validity end timestamp"),
                    ("--graph <name>", "Target graph (default: active graph)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned entity add person \"Ada Lovelace\" --attr active=true"),
            footer: None,
        },
        "entity get" => Page {
            usage: &["entity get <id> [options]"],
            about: "Inspect a single entity node by id.",
            sections: &[(
                "Options",
                &[
                    ("--graph <name>", "Target graph (default: active graph)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned entity get ent-123"),
            footer: None,
        },
        "entity list" => Page {
            usage: &["entity list [options]"],
            about: "List entity nodes in a graph, optionally filtered by entity type.",
            sections: &[(
                "Options",
                &[
                    (
                        "--type <entity_type>",
                        "Filter by entity type (e.g. person, tool)",
                    ),
                    ("--limit <n>", "Maximum entities to return (default: 20)"),
                    ("--offset <n>", "Number of entities to skip (default: 0)"),
                    ("--all", "Return all matching entities without pagination"),
                    ("--graph <name>", "Target graph (default: active graph)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned entity list --type project"),
            footer: None,
        },
        "entity link" => Page {
            usage: &["entity link <from_id> <relation> <to_id> [options]"],
            about: "Add a typed relationship edge between two entities.",
            sections: &[(
                "Options",
                &[
                    ("--graph <name>", "Target graph (default: active graph)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned entity link ent-1 depends_on ent-2"),
            footer: None,
        },
        "entity close" => Page {
            usage: &["entity close <id> [options]"],
            about: "Close an open entity node in the graph.",
            sections: &[(
                "Options",
                &[
                    ("--graph <name>", "Target graph (default: active graph)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned entity close ent-123"),
            footer: None,
        },
        "graph" => Page {
            usage: &["graph <action> [arguments] [options]"],
            about: "Keep separate memories, for example one graph for work and one for home.",
            sections: &[
                (
                    "Commands",
                    &[
                        ("list", "List your graphs"),
                        ("create <name>", "Create a graph"),
                        (
                            "show [graph]",
                            "Show what is in a graph (--all: every graph)",
                        ),
                        ("use [name]", "Choose the active graph, or print it"),
                        ("rename <graph> <name>", "Rename a graph"),
                        ("delete <graph>", "Delete a graph with everything in it"),
                        ("schema <action>", "Manage the types a graph can hold"),
                    ],
                ),
                ("Options", &[HELP_ROW]),
            ],
            note: None,
            example: Some("superaligned graph show default"),
            footer: Some("Run `superaligned graph <action> --help` for an action's options."),
        },
        "graph use" | "graph current" => Page {
            usage: &["graph use [name] [options]"],
            about: "Choose the active graph, or print its name when no name is given.",
            sections: &[("Options", &[URL_ROW, CONFIG_ROW, HELP_ROW])],
            note: None,
            example: Some("superaligned graph use coding"),
            footer: None,
        },
        "graph show" | "graph stats" => Page {
            usage: &["graph show [graph] [options]", "graph show --all [options]"],
            about: "Show how much a graph holds, by type.",
            sections: &[(
                "Options",
                &[
                    ("--graph <name>", "Which graph (default: the active one)"),
                    ("--all", "One line for every graph"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned graph show --all"),
            footer: None,
        },
        "graph schema" => Page {
            usage: &["graph schema <action> [arguments] [options]"],
            about: "Manage schemas: the types of memories and links a graph can hold.",
            sections: &[
                (
                    "Commands",
                    &[
                        ("list", "List schemas"),
                        ("create <schema>", "Create a schema"),
                        ("show [graph]", "Print the schema of a graph"),
                        ("use [graph] <schema>", "Give a graph a schema"),
                        ("import [graph]", "Read a schema from a YAML file"),
                    ],
                ),
                ("Options", &[HELP_ROW]),
            ],
            note: None,
            example: Some("superaligned graph schema show default"),
            footer: Some(
                "Run `superaligned graph schema <action> --help` for an action's options.",
            ),
        },
        "graph schema list" => Page {
            usage: &["graph schema list [options]"],
            about: "List schemas and their versions.",
            sections: &[(
                "Options",
                &[
                    ("--limit <n>", "Most schemas to print (default: 50)"),
                    ("--offset <n>", "Skip the first schemas (default: 0)"),
                    ("--all", "Print all schemas"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned graph schema list"),
            footer: None,
        },
        "graph schema create" => Page {
            usage: &["graph schema create <schema> [options]"],
            about: "Create a schema, empty, from a YAML file or from an existing graph.",
            sections: &[(
                "Options",
                &[
                    ("--file <path>", "YAML file, or - for stdin"),
                    ("--from <graph>", "Copy the schema of this graph"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned graph schema create coding_profile --file coding.yaml"),
            footer: None,
        },
        "graph schema show" | "graph schema get" => Page {
            usage: &["graph schema show [graph] [options]"],
            about: "Print the schema of a graph as YAML.",
            sections: &[(
                "Options",
                &[
                    ("--graph <name>", "Which graph (default: the active one)"),
                    ("--revision <integer>", "Print this version of the schema"),
                    ("--json", "Print JSON instead of YAML"),
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned graph schema show default"),
            footer: None,
        },
        "graph schema import" => Page {
            usage: &["graph schema import [graph] [options]"],
            about: "Read a schema from a YAML file.",
            sections: &[(
                "Options",
                &[
                    ("--graph <name>", "Which graph (default: the active one)"),
                    ("--file <path>", "YAML file, or - for stdin"),
                    (
                        "--input <@file|yaml|->",
                        "The YAML or JSON itself, @file or -",
                    ),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned graph schema import coding_profile --file coding.yaml"),
            footer: None,
        },
        "graph schema use" | "graph schema bind" => Page {
            usage: &["graph schema use [graph] <schema> [options]"],
            about: "Give a graph a schema.",
            sections: &[(
                "Options",
                &[
                    ("--graph <name>", "Which graph (default: the active one)"),
                    (
                        "--schema <file|spec>",
                        "YAML file (stored as <graph>_schema), default, none, <schema>, <schema>@<version>, or JSON",
                    ),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned graph schema use default coding_profile"),
            footer: None,
        },
        "playbook" | "playbooks" => Page {
            usage: &["playbook [action] [options]"],
            about: "See and manage playbooks: steps that worked, saved for the next time.",
            sections: &[
                (
                    "Commands",
                    &[
                        ("list", "List playbooks (default)"),
                        ("show <id>", "Print the steps"),
                        ("worked <id>", "Note that it worked"),
                        ("outdated <id> [reason]", "Note that it no longer works"),
                        ("delete <id>", "Delete a playbook"),
                        ("stats", "Show how often playbooks were used"),
                        ("export", "Write playbooks as SKILL.md files"),
                    ],
                ),
                (
                    "Options",
                    &[
                        ("--graph <name>", "Which graph (default: the active one)"),
                        JSON_ROW,
                        URL_ROW,
                        CONFIG_ROW,
                        HELP_ROW,
                    ],
                ),
            ],
            note: Some("`superaligned tidy` finds playbooks that are the same and joins them."),
            example: Some("superaligned playbook show pb_1"),
            footer: Some("Run `superaligned playbook <action> --help` for an action's options."),
        },
        "playbook list" | "playbooks list" => Page {
            usage: &["playbook [list] [options]"],
            about: "List playbooks.",
            sections: &[(
                "Options",
                &[
                    ("--project <name>", "Only this project"),
                    (
                        "--lifecycle <state>",
                        "Only active, outdated, paused or all",
                    ),
                    (
                        "-q, --search <text>",
                        "Only with this text in the name, goal or steps",
                    ),
                    ("--limit <1..200>", "Most playbooks to print"),
                    ("--graph <name>", "Which graph (default: the active one)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned playbook list -q deploy"),
            footer: None,
        },
        "playbook show" | "playbooks show" => Page {
            usage: &["playbook show <id> [options]"],
            about: "Print the steps of a playbook and how often it worked.",
            sections: &[(
                "Options",
                &[
                    ("--agent-format", "Print it as an agent sees it"),
                    ("--graph <name>", "Which graph (default: the active one)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned playbook show pb_1 --agent-format"),
            footer: None,
        },
        "playbook worked" | "playbooks verify" => Page {
            usage: &["playbook worked <id> [options]"],
            about: "Note that a playbook worked. One that was outdated is active again.",
            sections: &[(
                "Options",
                &[
                    ("--agent <name>", "Agent that used it"),
                    ("--note <text>", "Note to keep with it"),
                    ("--graph <name>", "Which graph (default: the active one)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned playbook worked pb_1 --agent claude-code"),
            footer: None,
        },
        "playbook outdated" | "playbooks stale" => Page {
            usage: &["playbook outdated <id> [reason] [options]"],
            about: "Note that a playbook no longer works, so that agents check it first.",
            sections: &[(
                "Options",
                &[
                    ("--reason <text>", "Why (or give it after the id)"),
                    ("--agent <name>", "Agent that found out"),
                    ("--graph <name>", "Which graph (default: the active one)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned playbook outdated pb_1 \"Moved to PG 19\""),
            footer: None,
        },
        "playbook delete" | "playbooks remove" => Page {
            usage: &["playbook delete <id> [options]"],
            about: "Delete a playbook and the steps that only it uses.",
            sections: &[(
                "Options",
                &[
                    ("--graph <name>", "Which graph (default: the active one)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned playbook delete pb_1"),
            footer: None,
        },
        "playbook stats" | "playbooks reuse" => Page {
            usage: &["playbook stats [options]"],
            about: "Show how often memories and playbooks were used, by which agent, and what one agent learned from another.",
            sections: &[(
                "Options",
                &[
                    ("--days <1..90>", "How many days back (default: 7)"),
                    ("--project <name>", "Only this project"),
                    (
                        "--limit <1..100>",
                        "Most recent uses to print (default: 25)",
                    ),
                    ("--graph <name>", "Which graph (default: the active one)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned playbook stats --days 14"),
            footer: None,
        },
        "playbook export" | "playbooks export-skills" => Page {
            usage: &["playbook export [options]"],
            about: "Write each playbook that worked as a SKILL.md file for Claude Code.",
            sections: &[(
                "Options",
                &[
                    (
                        "--min-verified <n>",
                        "Must have worked this often (default: 1)",
                    ),
                    (
                        "--out <dir>",
                        "Folder to write to (default: ./.claude/skills)",
                    ),
                    ("--project <name>", "Only this project"),
                    ("--graph <name>", "Which graph (default: the active one)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: Some("SKILL.md files that this command did not write are left alone."),
            example: Some("superaligned playbook export --min-verified 2 --out ~/.claude/skills"),
            footer: None,
        },
        "migrate" => Page {
            usage: &["use cloud --copy", "migrate cloud [options]"],
            about: "Old name. `superaligned use cloud --copy` copies the memories on this computer to Superaligned Cloud and switches to it.",
            sections: &[("Options", &[CONFIG_ROW, HELP_ROW])],
            note: None,
            example: Some("superaligned use cloud --copy"),
            footer: Some(
                "Run `superaligned migrate cloud --help` for the options of the old command.",
            ),
        },
        "migrate cloud" => Page {
            usage: &["migrate cloud [options]"],
            about: "Copy the memories on this computer to Superaligned Cloud. `superaligned use cloud --copy` does this and switches to the cloud.",
            sections: &[(
                "Options",
                &[
                    ("--dry-run", "Show what would be copied, write nothing"),
                    (
                        "--graphs <a,b>",
                        "Migrate only the specified comma-separated graphs",
                    ),
                    ("--all", "Migrate all local graphs (default)"),
                    (
                        "--include-candidates",
                        "Include unconfirmed candidate memories",
                    ),
                    (
                        "--include-history",
                        "Also paused, hidden and replaced memories",
                    ),
                    (
                        "--remove-personal-data",
                        "Ask the server to remove personal data",
                    ),
                    (
                        "--resume [run-id]",
                        "Resume an interrupted migration from its checkpoint",
                    ),
                    (
                        "--switch",
                        "Switch active mode to Cloud after target verification",
                    ),
                    (
                        "--no-switch",
                        "Keep active mode unchanged after migration (default)",
                    ),
                    (
                        "--keep-local",
                        "Preserve local database after migration (always true)",
                    ),
                    ("--url <url>", "Target Cloud server URL override"),
                    ("--token <token>", "Target Cloud bearer token override"),
                    ("--local-url <url>", "Source local server URL override"),
                    JSON_ROW,
                    ("--ndjson", "Emit newline-delimited JSON progress events"),
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: Some(
                "Checkpoints are written atomically to ~/.superaligned/migrations/<run-id>.json.",
            ),
            example: Some("superaligned migrate cloud --switch"),
            footer: None,
        },
        "events" => Page {
            usage: &[
                "events emit <kind> [options]",
                "events list [options]",
                "events usage [options]",
            ],
            about: "Append durable graph events that atomically fold schema signals, or stream the resumable event log.",
            sections: &[
                (
                    "Commands",
                    &[
                        ("emit <kind>", "Append an event and fold matching signals"),
                        ("list", "List events after a cursor with filters"),
                        ("usage", "Summarize per-session agent usage by day"),
                    ],
                ),
                (
                    "Options",
                    &[
                        ("--graph <name>", "Target graph (default: default)"),
                        URL_ROW,
                        JSON_ROW,
                        CONFIG_ROW,
                        HELP_ROW,
                    ],
                ),
            ],
            note: None,
            example: Some("superaligned events emit playbook.succeeded --target n_1"),
            footer: Some("Run `superaligned events <action> --help` for options."),
        },
        "events emit" => Page {
            usage: &["events emit <kind> [options]"],
            about: "Append an immutable event to the graph event log and fold matching schema signals onto target nodes.",
            sections: &[(
                "Options",
                &[
                    ("--target <id>", "Target node id (repeatable)"),
                    ("--item <id>", "Optional child item node id"),
                    ("--agent <name>", "Optional agent or harness identifier"),
                    ("--session-key <key>", "Optional session key"),
                    ("--project <name>", "Project it belongs to"),
                    ("--payload <json>", "Optional JSON object payload"),
                    ("--graph <name>", "Target graph (default: default)"),
                    ("--token <token>", "Optional bearer token override"),
                    URL_ROW,
                    JSON_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned events emit style.approved --target n_1"),
            footer: None,
        },
        "events list" => Page {
            usage: &["events list [options]"],
            about: "Stream durable graph events ordered by id using a resumable cursor.",
            sections: &[(
                "Options",
                &[
                    (
                        "--after <cursor>",
                        "Return events with id > cursor (default 0)",
                    ),
                    ("--kind <csv>", "Optional comma-separated event kind filter"),
                    ("--project <name>", "Only this project"),
                    ("--target <id>", "Optional target node id filter"),
                    ("--limit <n>", "Maximum events to return (1-200)"),
                    ("--graph <name>", "Target graph (default: default)"),
                    ("--token <token>", "Optional bearer token override"),
                    URL_ROW,
                    JSON_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned events list --after 0 --limit 50 --json"),
            footer: None,
        },
        "events usage" => Page {
            usage: &["events usage [options]"],
            about: "Summarize session.usage events per day and harness: sessions, exploration calls and time to first edit or answer (p50), tool calls, edits, failures and tokens by type; with the worker holdout_rate set, holdout vs treated session medians per harness.",
            sections: &[(
                "Options",
                &[
                    ("--days <n>", "Days to include, counting today (default 7)"),
                    ("--graph <name>", "Target graph (default: default)"),
                    ("--token <token>", "Optional bearer token override"),
                    URL_ROW,
                    JSON_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned events usage --days 30"),
            footer: None,
        },

        _ => return None,
    })
}

#[must_use]
pub fn for_topic(topic: &str) -> Vec<String> {
    page(topic).map_or_else(|| top(env!("CARGO_PKG_VERSION")), |pg| render_page(&pg))
}

#[cfg(test)]
mod tests {
    use super::*;

    const TOPICS: &[&str] = &[
        "search",
        "memory search",
        "remember",
        "memory add",
        "correct",
        "memory correct",
        "forget",
        "memory forget",
        "list",
        "memory list",
        "memory replaced",
        "show",
        "memory get",
        "memory neighbors",
        "init",
        "login",
        "logout",
        "use",
        "connect",
        "install",
        "disconnect",
        "import",
        "export",
        "status",
        "worker status",
        "worker logs",
        "doctor",
        "worker check",
        "worker retry",
        "update",
        "start",
        "stop",
        "tidy",
        "consolidate",
        "graph gc",
        "playbooks duplicates",
        "playbooks merge",
        "config",
        "config show",
        "config enable",
        "config disable",
        "config set",
        "config reset",
        "config learning",
        "worker setup",
        "config embeddings",
        "embeddings",
        "embeddings status",
        "embeddings setup",
        "embeddings backfill",
        "embeddings rebuild",
        "embeddings clear",
        "config provider",
        "config provider list",
        "config provider show",
        "config provider add",
        "config provider update",
        "config provider test",
        "config provider set-default",
        "serve",
        "service",
        "worker",
        "mcp",
        "hook",
        "memory",
        "memory restore",
        "memory update",
        "memory retract",
        "memory link",
        "entity",
        "entity add",
        "entity get",
        "entity list",
        "entity link",
        "entity close",
        "graph",
        "graph use",
        "graph current",
        "graph show",
        "graph stats",
        "graph schema",
        "graph schema list",
        "graph schema create",
        "graph schema show",
        "graph schema get",
        "graph schema import",
        "graph schema use",
        "graph schema bind",
        "playbook",
        "playbooks",
        "playbook list",
        "playbooks list",
        "playbook show",
        "playbooks show",
        "playbook worked",
        "playbooks verify",
        "playbook outdated",
        "playbooks stale",
        "playbook delete",
        "playbooks remove",
        "playbook stats",
        "playbooks reuse",
        "playbook export",
        "playbooks export-skills",
        "migrate",
        "migrate cloud",
        "events",
        "events emit",
        "events list",
        "events usage",
    ];

    #[test]
    fn every_static_help_page_fits_within_80_columns_and_has_no_ansi_in_plain() {
        let mut pages = vec![("top", top_with(Paint::plain(), "0.3.0"))];
        for &topic in TOPICS {
            let pg = page(topic).unwrap_or_else(|| panic!("missing page {topic}"));
            pages.push((topic, render_page_with(Paint::plain(), &pg)));
        }
        for (name, lines) in pages {
            assert!(
                lines.iter().any(|l| l == "Usage:"),
                "{name}: missing Usage:"
            );
            for line in lines {
                assert!(!line.contains('\x1b'), "{name}: unexpected ANSI: {line:?}");
                assert!(
                    line.chars().count() <= WIDTH,
                    "{name}: {} cols > {WIDTH}: {line}",
                    line.chars().count()
                );
            }
        }
    }

    #[test]
    fn dynamic_page_wraps_long_flags_within_80_columns() {
        let lines = render_dynamic_page_with(
            Paint::plain(),
            &["graph apply [options]".to_owned()],
            "Apply an atomic batch of operations to a graph.",
            &[
                (
                    "--structured-attributes <object>".to_owned(),
                    "Required. Key-value attributes attached to the written memory node across revisions.".to_owned(),
                ),
                ("-h, --help".to_owned(), "Print help".to_owned()),
            ],
            Some("Array and object values accept JSON, @file, or - for stdin."),
            None,
        );
        for line in &lines {
            assert!(
                line.chars().count() <= WIDTH,
                "{} cols > {WIDTH}: {line}",
                line.chars().count()
            );
        }
    }
}
