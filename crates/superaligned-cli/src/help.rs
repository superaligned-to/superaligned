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
        "Setup",
        &[
            ("init", "Set up local storage, config, and worker"),
            (
                "config [action]",
                "Inspect, toggle, and tune worker features",
            ),
            (
                "connect <harness>",
                "Connect an agent harness (MCP and hooks)",
            ),
            ("disconnect <harness>", "Disconnect an agent harness"),
            ("import <source>", "Import existing memories and sessions"),
        ],
    ),
    (
        "Run",
        &[
            ("serve", "Run the local memory server in foreground"),
            (
                "service <action>",
                "Manage background server and worker services",
            ),
            (
                "worker <action>",
                "Configure, inspect, and retry the memory worker",
            ),
            (
                "mcp [harness]",
                "Run the STDIO MCP bridge to the local server",
            ),
        ],
    ),
    (
        "Memory",
        &[
            ("recall <prompt>", "Recall memories for a prompt"),
            (
                "graph <action>",
                "Manage graphs, nodes, edges, ontology, and stats",
            ),
        ],
    ),
    (
        "Inspect",
        &[
            ("doctor", "Check storage, server, worker, and harnesses"),
            ("update", "Update superaligned to the latest release"),
        ],
    ),
    (
        "Options",
        &[CONFIG_ROW, HELP_ROW, ("-V, --version", "Print the version")],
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
        "local-first memory graph for AI agents".to_owned(),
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
        "init" => Page {
            usage: &["init [options]"],
            about: "Set up local PostgreSQL storage, write bfm.toml, and configure the memory extraction worker.",
            sections: &[(
                "Options",
                &[
                    ("--yes", "Use defaults without prompting"),
                    ("--force", "Overwrite an existing config file"),
                    ("--docker", "Provision PostgreSQL in a Docker container"),
                    (
                        "--database-url <url>",
                        "Connect to an existing PostgreSQL database",
                    ),
                    (
                        "--provider <name>",
                        "openai, passthrough, claude-code, codex, opencode, antigravity, pi, plasma, gemini, cursor, amp, goose, copilot",
                    ),
                    ("--llm-base-url <url>", "OpenAI-compatible API base URL"),
                    ("--llm-model <model>", "Model name for LLM extraction"),
                    ("--llm-api-key <key>", "API key for the LLM provider"),
                    ("--config <path>", "Config file path to write"),
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned init --yes --provider opencode"),
            footer: None,
        },
        "config" => Page {
            usage: &[
                "config [show] [--json]",
                "config enable <feature> [--restart]",
                "config disable <feature> [--restart]",
                "config set <key> <value> [--restart]",
                "config reset <key> [--restart]",
            ],
            about: "Inspect, toggle, and tune smart retrieval, dynamic injection, and async context curator features in ~/.superaligned/worker.toml.",
            sections: &[
                (
                    "Commands",
                    &[
                        ("show", "Print effective feature toggles and settings"),
                        ("enable <feature>", "Enable a feature toggle"),
                        ("disable <feature>", "Disable a feature toggle"),
                        ("set <key> <value>", "Set a worker configuration value"),
                        ("reset <key>", "Remove a key so its default applies"),
                    ],
                ),
                (
                    "Features",
                    &[
                        ("curator", "Async context curator (alias: async-curator)"),
                        (
                            "mid-turn",
                            "Mid-turn hook injection (alias: mid-turn-injection)",
                        ),
                        ("dedup", "Per-session memory dedup (alias: session-dedup)"),
                        (
                            "strict-workspace",
                            "Strict workspace recall (alias: workspace-scoping)",
                        ),
                        (
                            "relevance-threshold",
                            "Recall relevance filter (alias: min-relevance)",
                        ),
                        (
                            "dm-in-groups",
                            "DM recall in group chats (alias: allow-dm-in-groups)",
                        ),
                    ],
                ),
                (
                    "Options",
                    &[
                        JSON_ROW,
                        ("--restart", "Restart the background worker after saving"),
                        ("--worker-config <path>", "Worker config file path"),
                        HELP_ROW,
                    ],
                ),
            ],
            note: Some(
                "Keys accept kebab-case or snake_case. API keys are stored with mode 600 and never printed.",
            ),
            example: Some("superaligned config enable curator --restart"),
            footer: Some("Run `superaligned config <action> --help` for an action's options."),
        },
        "config show" => Page {
            usage: &["config show [options]", "config [--json]"],
            about: "Display effective worker feature toggles and curator settings from worker.toml with environment overrides and optional live daemon status.",
            sections: &[(
                "Options",
                &[
                    JSON_ROW,
                    ("--worker-config <path>", "Worker config file path"),
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned config show --json"),
            footer: None,
        },
        "config enable" => Page {
            usage: &["config enable <feature> [--restart]"],
            about: "Enable a worker retrieval, injection, or curator feature in worker.toml.",
            sections: &[
                (
                    "Features",
                    &[
                        ("curator", "Async context curator (alias: async-curator)"),
                        (
                            "mid-turn",
                            "Mid-turn hook injection (alias: mid-turn-injection)",
                        ),
                        ("dedup", "Per-session memory dedup (alias: session-dedup)"),
                        (
                            "strict-workspace",
                            "Strict workspace recall (alias: workspace-scoping)",
                        ),
                        (
                            "relevance-threshold",
                            "Recall relevance filter (alias: min-relevance)",
                        ),
                        (
                            "dm-in-groups",
                            "DM recall in group chats (alias: allow-dm-in-groups)",
                        ),
                    ],
                ),
                (
                    "Options",
                    &[
                        ("--restart", "Restart the background worker after saving"),
                        ("--worker-config <path>", "Worker config file path"),
                        HELP_ROW,
                    ],
                ),
            ],
            note: None,
            example: Some("superaligned config enable curator --restart"),
            footer: None,
        },
        "config disable" => Page {
            usage: &["config disable <feature> [--restart]"],
            about: "Disable a worker retrieval, injection, or curator feature in worker.toml.",
            sections: &[
                (
                    "Features",
                    &[
                        ("curator", "Async context curator (alias: async-curator)"),
                        (
                            "mid-turn",
                            "Mid-turn hook injection (alias: mid-turn-injection)",
                        ),
                        ("dedup", "Per-session memory dedup (alias: session-dedup)"),
                        (
                            "strict-workspace",
                            "Strict workspace recall (alias: workspace-scoping)",
                        ),
                        (
                            "relevance-threshold",
                            "Recall relevance filter (sets min_relevance = 0.0)",
                        ),
                        (
                            "dm-in-groups",
                            "DM recall in group chats (alias: allow-dm-in-groups)",
                        ),
                    ],
                ),
                (
                    "Options",
                    &[
                        ("--restart", "Restart the background worker after saving"),
                        ("--worker-config <path>", "Worker config file path"),
                        HELP_ROW,
                    ],
                ),
            ],
            note: None,
            example: Some("superaligned config disable mid-turn --restart"),
            footer: None,
        },
        "config set" => Page {
            usage: &["config set <key> <value> [--restart]"],
            about: "Set a validated worker configuration value in worker.toml while preserving all existing tables and keys.",
            sections: &[
                (
                    "Keys",
                    &[
                        ("min-relevance", "Recall relevance threshold (0.0..=1.0)"),
                        ("inject-max-items", "Max memory items injected per hook"),
                        ("inject-max-tokens", "Max token budget injected per hook"),
                        ("strict-workspace", "Restrict recall to active workspace"),
                        (
                            "mid-turn-injection",
                            "Mid-turn hook injection (alias: mid-turn)",
                        ),
                        ("session-dedup", "Per-session dedup (alias: dedup)"),
                        (
                            "allow-dm-in-groups",
                            "DM recall in groups (alias: dm-in-groups)",
                        ),
                        ("default-graph", "Default graph name for recall and writes"),
                        ("curator.mode", "Curator mode (off|async|on|true|false)"),
                        ("curator.base-url", "OpenAI-compatible HTTP(S) base URL"),
                        ("curator.model", "Curator model name"),
                        ("curator.api-key", "Curator API key (stored mode 600)"),
                        ("curator.timeout-ms", "Curator request timeout in ms"),
                        ("curator.max-items", "Max curated items queued per run"),
                        ("curator.max-tokens", "Max curated token budget per drain"),
                        ("curator.ttl-secs", "Curator outbox item TTL in seconds"),
                        (
                            "curator.min-interval-ms",
                            "Min interval between curator runs in ms",
                        ),
                        (
                            "curator.candidate-limit",
                            "Max recall candidates sent to curator",
                        ),
                    ],
                ),
                (
                    "Options",
                    &[
                        ("--restart", "Restart the background worker after saving"),
                        ("--worker-config <path>", "Worker config file path"),
                        HELP_ROW,
                    ],
                ),
            ],
            note: Some("All keys also accept snake_case spelling."),
            example: Some("superaligned config set min-relevance 0.5 --restart"),
            footer: None,
        },
        "config reset" => Page {
            usage: &["config reset <key> [--restart]"],
            about: "Remove a configuration key from worker.toml so the default value applies.",
            sections: &[(
                "Options",
                &[
                    ("--restart", "Restart the background worker after saving"),
                    ("--worker-config <path>", "Worker config file path"),
                    HELP_ROW,
                ],
            )],
            note: Some("Accepts any key supported by `superaligned config set`."),
            example: Some("superaligned config reset min-relevance"),
            footer: None,
        },
        "connect" | "install" => Page {
            usage: &["connect <harness|--all|--list> [options]"],
            about: "Connect one or all detected AI agent harnesses to Superaligned via MCP and ACLP lifecycle hooks.",
            sections: &[(
                "Options",
                &[
                    ("--all", "Connect every detected agent harness"),
                    ("--list", "List supported harnesses and connection status"),
                    ("--json", "Output JSON (with --list)"),
                    URL_ROW,
                    ("--mcp-only", "Configure MCP only and skip ACLP hooks"),
                    ("--aclp-url <url>", "ACLP worker endpoint URL"),
                    (
                        "--server-name <name>",
                        "ACLP server registry name (default: bfm)",
                    ),
                    ("--dry-run", "Preview changes without writing files"),
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned connect --all"),
            footer: None,
        },
        "disconnect" | "uninstall" => Page {
            usage: &["disconnect <harness|--all> [options]"],
            about: "Remove Superaligned MCP entries and ACLP lifecycle hooks from one or all agent harnesses.",
            sections: &[(
                "Options",
                &[
                    ("--all", "Disconnect every connected agent harness"),
                    (
                        "--server-name <name>",
                        "ACLP server registry name (default: bfm)",
                    ),
                    ("--dry-run", "Preview changes without writing files"),
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned disconnect cursor"),
            footer: None,
        },
        "import" => Page {
            usage: &[
                "import openclaw [options]",
                "import <file>... [--graph <name>]",
            ],
            about: "Import existing OpenClaw memory files and session transcripts, or ingest local markdown and text files into a graph.",
            sections: &[
                (
                    "Sources",
                    &[
                        (
                            "openclaw",
                            "Import OpenClaw MEMORY.md, USER.md, and sessions",
                        ),
                        (
                            "<file>...",
                            "Import one or more local markdown or text files",
                        ),
                    ],
                ),
                (
                    "Options",
                    &[
                        (
                            "--dir <path>",
                            "OpenClaw home directory (default: ~/.openclaw)",
                        ),
                        ("--graph <name>", "Target graph (default: active graph)"),
                        ("--agent <id>", "Only import a specific OpenClaw agent id"),
                        ("--include-groups", "Include group chat sessions"),
                        ("--dry-run", "Preview files and sessions without importing"),
                        (
                            "--reset-checkpoint",
                            "Re-import items recorded in import-state.json",
                        ),
                        (
                            "--passthrough",
                            "Write directly to graph without LLM worker extraction",
                        ),
                        (
                            "--concurrency <n>",
                            "Max parallel import items (default: 4 harness, 8 API)",
                        ),
                        URL_ROW,
                        CONFIG_ROW,
                        HELP_ROW,
                    ],
                ),
            ],
            note: None,
            example: Some("superaligned import openclaw --dry-run"),
            footer: None,
        },
        "serve" => Page {
            usage: &["serve [options]"],
            about: "Run the local Superaligned HTTP and MCP memory server in the foreground.",
            sections: &[("Options", &[CONFIG_ROW, HELP_ROW])],
            note: None,
            example: Some("superaligned serve"),
            footer: None,
        },
        "service" => Page {
            usage: &["service <install|uninstall|restart|status> [options]"],
            about: "Install, restart, inspect, or remove the background server and worker services (launchd on macOS, systemd on Linux).",
            sections: &[
                (
                    "Commands",
                    &[
                        ("install", "Install and start the background services"),
                        ("uninstall", "Stop and remove the background services"),
                        ("restart", "Restart the background services"),
                        ("status", "Show background service status"),
                    ],
                ),
                ("Options", &[CONFIG_ROW, HELP_ROW]),
            ],
            note: None,
            example: Some("superaligned service status"),
            footer: None,
        },
        "worker" => Page {
            usage: &["worker <status|setup|check|logs|retry> [options]"],
            about: "Configure, monitor, verify, and manage the memory extraction worker daemon and its spool queues.",
            sections: &[
                (
                    "Commands",
                    &[
                        (
                            "status",
                            "Show worker config, live health, and spool queues",
                        ),
                        ("setup", "Configure LLM extraction provider and routing"),
                        (
                            "check",
                            "Verify worker config, server, daemon, and provider",
                        ),
                        ("logs", "Print recent worker log lines"),
                        ("retry", "Re-queue failed turns into the active spool"),
                    ],
                ),
                ("Options", &[CONFIG_ROW, HELP_ROW]),
            ],
            note: None,
            example: Some("superaligned worker status"),
            footer: Some("Run `superaligned worker <action> --help` for an action's options."),
        },
        "worker status" => Page {
            usage: &["worker status [options]"],
            about: "Show worker configuration, live ACLP daemon health, feature toggles, curator metrics, and pending or failed spool queue counts.",
            sections: &[("Options", &[JSON_ROW, HELP_ROW])],
            note: None,
            example: Some("superaligned worker status --json"),
            footer: None,
        },
        "worker setup" => Page {
            usage: &["worker setup [options]"],
            about: "Write or update ~/.superaligned/worker.toml with LLM extraction provider, retrieval, injection, and async curator options.",
            sections: &[(
                "Options",
                &[
                    (
                        "--provider <name>",
                        "openai, passthrough, claude-code, codex, opencode, antigravity, pi, plasma, gemini, cursor, amp, goose, copilot",
                    ),
                    ("--llm-base-url <url>", "OpenAI-compatible API base URL"),
                    ("--llm-model <model>", "Model name for LLM extraction"),
                    ("--llm-api-key <key>", "API key for the LLM provider"),
                    (
                        "--default-graph <name>",
                        "Default target graph for extracted memories",
                    ),
                    (
                        "--allow-dm-in-groups",
                        "Allow DM memory recall in group sessions (=true|=false)",
                    ),
                    ("--curator <mode>", "Async curator mode: off, async, or on"),
                    (
                        "--curator-base-url <url>",
                        "OpenAI-compatible base URL for curator",
                    ),
                    (
                        "--curator-model <model>",
                        "Model name for the async curator",
                    ),
                    ("--curator-api-key <key>", "API key for the async curator"),
                    (
                        "--curator-timeout-ms <ms>",
                        "Curator request timeout in milliseconds",
                    ),
                    (
                        "--inject-max-items <n>",
                        "Max memory items injected per hook",
                    ),
                    (
                        "--inject-max-tokens <n>",
                        "Max token budget injected per hook",
                    ),
                    (
                        "--min-relevance <0..1>",
                        "Minimum recall relevance threshold (0 disables)",
                    ),
                    (
                        "--mid-turn-injection",
                        "Enable mid-turn injection (=true|=false)",
                    ),
                    (
                        "--session-dedup",
                        "Deduplicate injected memories (=true|=false)",
                    ),
                    (
                        "--strict-workspace",
                        "Restrict recall to active workspace (=true|=false)",
                    ),
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some(
                "superaligned worker setup --provider openai \\\n  --llm-base-url https://api.openai.com/v1 --llm-model gpt-4.1-mini",
            ),
            footer: None,
        },
        "worker check" => Page {
            usage: &["worker check"],
            about: "Verify worker config, server reachability, live worker daemon health, and configured extraction provider.",
            sections: &[("Options", &[HELP_ROW])],
            note: None,
            example: None,
            footer: None,
        },
        "worker logs" => Page {
            usage: &["worker logs [options]"],
            about: "Print trailing lines from the background worker log file.",
            sections: &[(
                "Options",
                &[
                    (
                        "--lines <n>",
                        "Number of trailing log lines to print (default: 50)",
                    ),
                    ("--all", "Print the entire worker log file"),
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned worker logs --lines 100"),
            footer: None,
        },
        "worker retry" => Page {
            usage: &["worker retry"],
            about: "Move failed spool entries back into the active spool so the worker retries extraction.",
            sections: &[("Options", &[HELP_ROW])],
            note: None,
            example: None,
            footer: None,
        },
        "mcp" => Page {
            usage: &["mcp [harness] [options]"],
            about: "Bridge newline-delimited STDIO JSON-RPC 2.0 MCP traffic to a Superaligned HTTP server.",
            sections: &[
                (
                    "Arguments",
                    &[(
                        "[harness]",
                        "Optional compatibility label passed by desktop or editor hosts",
                    )],
                ),
                ("Options", &[URL_ROW, CONFIG_ROW, HELP_ROW]),
            ],
            note: None,
            example: Some("superaligned mcp"),
            footer: None,
        },
        "hook" => Page {
            usage: &["hook <harness> <event>"],
            about: "Run an ACLP lifecycle hook for an agent harness, reading the event payload as JSON from stdin.",
            sections: &[("Options", &[HELP_ROW])],
            note: None,
            example: None,
            footer: None,
        },
        "doctor" => Page {
            usage: &["doctor [options]"],
            about: "Check local PostgreSQL storage, server health, background services, worker daemon, and connected agent harnesses.",
            sections: &[(
                "Options",
                &[
                    ("--fix", "Install missing local PostgreSQL binaries"),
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
            about: "Download and install the latest Superaligned release binaries, optionally restarting background services.",
            sections: &[(
                "Options",
                &[
                    ("--check", "Check for a newer release without installing"),
                    ("--version <tag>", "Install a specific release version"),
                    (
                        "--force",
                        "Replace even when up to date or externally managed",
                    ),
                    (
                        "--no-restart",
                        "Do not restart background services after updating",
                    ),
                    JSON_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned update --check"),
            footer: None,
        },
        "graph" => Page {
            usage: &["graph <action> [arguments] [options]"],
            about: "Manage knowledge graphs, ontology profiles, nodes, edges, lexical search, structured queries, and traversal.",
            sections: &[
                (
                    "Graphs",
                    &[
                        ("list", "List all graphs and their ontology bindings"),
                        (
                            "create <name>",
                            "Create a named graph (optionally with --schema)",
                        ),
                        ("get [graph]", "Inspect metadata, binding, and revision"),
                        (
                            "delete <graph>",
                            "Delete a graph and all of its stored state",
                        ),
                        (
                            "stats [graph]",
                            "Show live node and edge counts (or --all graphs)",
                        ),
                        (
                            "gc [graph]",
                            "Prune orphans, co_occurs, duplicates, and bad memories",
                        ),
                        ("use [name]", "Set or show the active graph"),
                        ("current", "Print the active graph name"),
                    ],
                ),
                (
                    "Ontology",
                    &[(
                        "ontology <action>",
                        "List, create, inspect, import, or bind ontologies",
                    )],
                ),
                (
                    "Nodes & Edges",
                    &[
                        ("apply", "Apply an atomic batch of graph mutations"),
                        ("nodes list", "List nodes in a graph (paginated by default)"),
                        ("node get <id>", "Read a single node by id"),
                        ("node erase <id>", "Permanently erase a node and its edges"),
                        ("edges list", "List edges in a graph (paginated by default)"),
                        ("edge get <id>", "Read a single edge by id"),
                    ],
                ),
                (
                    "Query",
                    &[
                        (
                            "search lexical <text>",
                            "Run BM25 lexical search over nodes",
                        ),
                        ("query", "Run a structured property query over nodes"),
                        ("traverse", "Walk a bounded k-hop neighborhood from seeds"),
                    ],
                ),
                ("Options", &[HELP_ROW]),
            ],
            note: None,
            example: Some("superaligned graph stats default"),
            footer: Some("Run `superaligned graph <action> --help` for an action's options."),
        },
        "graph use" => Page {
            usage: &["graph use [name] [options]"],
            about: "Set the active graph for CLI commands, or print the active graph when no name is given.",
            sections: &[("Options", &[URL_ROW, CONFIG_ROW, HELP_ROW])],
            note: None,
            example: Some("superaligned graph use coding"),
            footer: None,
        },
        "graph current" => Page {
            usage: &["graph current"],
            about: "Print the currently active graph name.",
            sections: &[("Options", &[HELP_ROW])],
            note: None,
            example: None,
            footer: None,
        },
        "graph stats" => Page {
            usage: &[
                "graph stats [graph] [options]",
                "graph stats --all [options]",
            ],
            about: "Show exact live node and edge counts grouped by type for one graph, or a summary table across all graphs with --all.",
            sections: &[(
                "Options",
                &[
                    ("--graph <name>", "Graph name (default: active graph)"),
                    ("--all", "Show summary stats for every graph"),
                    ("--json", "Print the full JSON response"),
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned graph stats --all"),
            footer: None,
        },
        "graph gc" => Page {
            usage: &["graph gc [graph] [options]"],
            about: "Prune uncited orphan turn nodes, remove synthetic co_occurs edges, merge duplicate prefixed entity nodes, and repair malformed memory nodes.",
            sections: &[(
                "Options",
                &[
                    ("--graph <name>", "Graph name (default: active graph)"),
                    ("--dry-run", "Report changes without modifying the graph"),
                    ("--json", "Print the full JSON response"),
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned graph gc default --dry-run"),
            footer: None,
        },
        "graph ontology" => Page {
            usage: &["graph ontology <action> [arguments] [options]"],
            about: "List, create, inspect, import, and bind YAML ontology profiles for knowledge graphs.",
            sections: &[
                (
                    "Commands",
                    &[
                        ("list", "List ontology profiles and revisions"),
                        ("create <profile>", "Create an ontology profile"),
                        ("bind [graph] <ontology>", "Bind a graph to an ontology"),
                        ("get [graph]", "Inspect a graph's ontology as YAML or JSON"),
                        (
                            "import [graph]",
                            "Import a YAML ontology document into a profile",
                        ),
                    ],
                ),
                ("Options", &[HELP_ROW]),
            ],
            note: None,
            example: Some("superaligned graph ontology get default"),
            footer: Some(
                "Run `superaligned graph ontology <action> --help` for an action's options.",
            ),
        },
        "graph ontology list" => Page {
            usage: &["graph ontology list [options]"],
            about: "List ontology profiles and their current revisions.",
            sections: &[(
                "Options",
                &[
                    ("--limit <n>", "Maximum profiles to return (default: 50)"),
                    ("--offset <n>", "Number of profiles to skip (default: 0)"),
                    ("--all", "Return all ontology profiles without pagination"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned graph ontology list"),
            footer: None,
        },
        "graph ontology create" => Page {
            usage: &["graph ontology create <profile> [options]"],
            about: "Create an ontology profile, optionally seeded from a YAML file or an existing graph.",
            sections: &[(
                "Options",
                &[
                    ("--file <path>", "Import ontology YAML from a file or -"),
                    ("--from <graph>", "Clone the ontology of an existing graph"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned graph ontology create coding_profile --file coding.yaml"),
            footer: None,
        },
        "graph ontology get" => Page {
            usage: &["graph ontology get [graph] [options]"],
            about: "Inspect the effective node and edge type definitions of a graph's ontology.",
            sections: &[(
                "Options",
                &[
                    ("--graph <name>", "Graph name (default: active graph)"),
                    (
                        "--revision <integer>",
                        "Optional non-negative ontology revision",
                    ),
                    ("--json", "Print JSON output instead of YAML"),
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned graph ontology get default"),
            footer: None,
        },
        "graph ontology import" => Page {
            usage: &["graph ontology import [graph] [options]"],
            about: "Import a YAML ontology document into an ontology profile graph.",
            sections: &[(
                "Options",
                &[
                    (
                        "--graph <name>",
                        "Target ontology graph (default: active graph)",
                    ),
                    ("--file <path>", "Import ontology YAML from a file or -"),
                    (
                        "--input <@file|yaml|->",
                        "Pass ontology YAML or JSON as @file, inline text, or -",
                    ),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some(
                "superaligned graph ontology import ontology_default --file default.yaml",
            ),
            footer: None,
        },
        "graph ontology bind" => Page {
            usage: &["graph ontology bind [graph] <ontology> [options]"],
            about: "Bind a graph to an ontology profile or schemaless mode.",
            sections: &[(
                "Options",
                &[
                    (
                        "--graph <name>",
                        "Target graph name (default: active graph)",
                    ),
                    (
                        "--ontology <spec>",
                        "default, none, <profile>, <profile>@<rev>, or JSON",
                    ),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned graph ontology bind default coding_profile"),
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
        "init",
        "config",
        "config show",
        "config enable",
        "config disable",
        "config set",
        "config reset",
        "connect",
        "disconnect",
        "import",
        "serve",
        "service",
        "worker",
        "worker status",
        "worker setup",
        "worker check",
        "worker logs",
        "worker retry",
        "mcp",
        "hook",
        "doctor",
        "update",
        "graph",
        "graph use",
        "graph current",
        "graph stats",
        "graph gc",
        "graph ontology",
        "graph ontology list",
        "graph ontology create",
        "graph ontology get",
        "graph ontology import",
        "graph ontology bind",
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
