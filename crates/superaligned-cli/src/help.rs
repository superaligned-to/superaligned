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
            ("login", "Sign in to Superaligned Personal Cloud"),
            ("logout", "Sign out of Superaligned Personal Cloud"),
            (
                "use [local|cloud]",
                "Show or switch between Local and Cloud mode",
            ),
            (
                "migrate <target>",
                "Migrate local memory graphs to Superaligned Cloud",
            ),
            ("init", "Set up memory on this computer or in the cloud"),
            (
                "config [action]",
                "Inspect, toggle, and tune engine and worker features",
            ),
            (
                "embeddings <action>",
                "Set up and inspect optional semantic embeddings",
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
                "Run the STDIO MCP bridge to the active server",
            ),
        ],
    ),
    (
        "Memory",
        &[
            ("recall <prompt>", "Recall memories for a prompt"),
            ("remember <content>", "Store a memory without raw JSON"),
            (
                "memory <action>",
                "Add, inspect, list, search, update, and retract memories",
            ),
            (
                "entity <action>",
                "Add, inspect, list, link, and close graph entities",
            ),
            (
                "graph <action>",
                "Manage graphs, nodes, edges, schema, and stats",
            ),
            (
                "playbooks [action]",
                "Inspect, verify, and manage structured playbooks and reuse",
            ),
            (
                "events <action>",
                "Emit graph signal events and stream the resumable event log",
            ),
            (
                "consolidate",
                "Run async memory consolidation, dedup, and dormancy pass",
            ),
        ],
    ),
    (
        "Inspect",
        &[
            ("status", "Show active mode, cloud account, and health"),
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
            usage: &["init [options]", "init --cloud [options]"],
            about: "Set up memory for your agents. In a terminal it asks first whether memories are kept on this computer or in Superaligned Cloud, and moves the agents that are already connected. With flags it asks nothing: --yes uses local PostgreSQL, --cloud --yes uses Superaligned Cloud.",
            sections: &[(
                "Options",
                &[
                    (
                        "--cloud",
                        "Use Superaligned Cloud and skip the first question",
                    ),
                    ("--url <url>", "Cloud server URL (with --cloud)"),
                    ("--token <token>", "Personal API token (with --cloud)"),
                    (
                        "--token-stdin",
                        "Read a Personal API token from stdin (with --cloud)",
                    ),
                    (
                        "--no-browser",
                        "Print sign-in URL without launching a browser (with --cloud)",
                    ),
                    (
                        "--no-service",
                        "Skip installing the background worker service (with --cloud)",
                    ),
                    ("--yes", "Use defaults without prompting"),
                    ("--connect", "Also connect detected agent harnesses"),
                    ("--no-connect", "Skip connecting harnesses (with --cloud)"),
                    (
                        "--no-instructions",
                        "Skip writing managed harness rule files when connecting",
                    ),
                    ("--force", "Overwrite an existing config file"),
                    ("--docker", "Provision PostgreSQL in a Docker container"),
                    (
                        "--database-url <url>",
                        "Connect to an existing PostgreSQL database",
                    ),
                    (
                        "--provider <name>",
                        "anthropic, openai, gemini-api, openrouter, ollama, lm-studio, cloud, passthrough, claude-code, codex, opencode, antigravity, pi, plasma, cursor, amp, goose, copilot",
                    ),
                    ("--llm-base-url <url>", "OpenAI-compatible API base URL"),
                    ("--llm-model <model>", "Model name for LLM extraction"),
                    ("--llm-api-key <key>", "API key for the LLM provider"),
                    (
                        "--embeddings <mode>",
                        "Optional semantic embeddings: off (default), ollama, openai",
                    ),
                    (
                        "--embeddings-url <url>",
                        "OpenAI-compatible /v1 embeddings base URL",
                    ),
                    (
                        "--embeddings-model <m>",
                        "Embedding model name (default local: qwen3-embedding:0.6b)",
                    ),
                    (
                        "--embeddings-dimensions <n>",
                        "Optional Matryoshka dimension cap (16-4096)",
                    ),
                    (
                        "--embeddings-api-key <key>",
                        "API key for remote embeddings endpoint",
                    ),
                    ("--config <path>", "Config file path to write"),
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned init --yes --provider opencode"),
            footer: None,
        },
        "consolidate" => Page {
            usage: &[
                "consolidate [--graph <name>] [--dry-run] [--limit <n>] [--url <url>] [--json]",
            ],
            about: "Run an idempotent, bounded consolidation pass: promote corroborated candidates, merge near-duplicate rules, link unresolved contradictions, and mark expired ephemeral memories dormant.",
            sections: &[(
                "Options",
                &[
                    ("--graph <name>", "Target graph (default: default)"),
                    ("--dry-run", "Preview changes without modifying the graph"),
                    (
                        "--limit <n>",
                        "Maximum operations per run (1-1000, default 100)",
                    ),
                    URL_ROW,
                    JSON_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: Some(
                "Also runs automatically in the background when learning.consolidation is enabled.",
            ),
            example: Some("superaligned consolidate --dry-run"),
            footer: None,
        },
        "embeddings" => Page {
            usage: &[
                "embeddings [status] [--json] [--graph <name>] [--url <url>]",
                "embeddings setup [--mode off|ollama|openai] [options]",
                "embeddings backfill [--graph <name>] [--url <url>]",
                "embeddings rebuild [--graph <name>] [--url <url>]",
                "embeddings clear [--graph <name>] [--url <url>]",
            ],
            about: "Manage optional zero-pgvector semantic embeddings and background backfill.",
            sections: &[
                (
                    "Commands",
                    &[
                        (
                            "status",
                            "Show embeddings state, coverage, RAM, and p50 latency",
                        ),
                        (
                            "setup",
                            "Configure Ollama or OpenAI-compatible embeddings in config.toml",
                        ),
                        (
                            "backfill",
                            "Trigger non-blocking async backfill for pending memories",
                        ),
                        (
                            "rebuild",
                            "Clear stored vectors and re-embed all live memories",
                        ),
                        ("clear", "Delete stored vectors from PostgreSQL and RAM"),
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
            note: Some(
                "Embeddings are strictly optional. Recall always fails open to BM25 when disabled or unreachable.",
            ),
            example: Some("superaligned embeddings setup --mode ollama --restart"),
            footer: Some("Run `superaligned embeddings <action> --help` for an action's options."),
        },
        "embeddings status" => Page {
            usage: &["embeddings status [--graph <name>] [--url <url>] [--json]"],
            about: "Show live embeddings status, backfill coverage, RAM footprint, and query latency.",
            sections: &[(
                "Options",
                &[
                    ("--graph <name>", "Target graph (default: default)"),
                    URL_ROW,
                    JSON_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned embeddings status --json"),
            footer: None,
        },
        "embeddings setup" => Page {
            usage: &["embeddings setup [--mode off|ollama|openai] [options]"],
            about: "Configure optional semantic embeddings in config.toml.",
            sections: &[(
                "Options",
                &[
                    ("--mode <mode>", "off, ollama (default), or openai"),
                    ("--base-url <url>", "OpenAI-compatible /v1 base URL"),
                    (
                        "--model <name>",
                        "Model name (default local: qwen3-embedding:0.6b)",
                    ),
                    (
                        "--dimensions <n>",
                        "Optional Matryoshka dimension cap (16-4096)",
                    ),
                    ("--api-key <key>", "API key for remote endpoint"),
                    (
                        "--min-cosine <f>",
                        "Semantic cosine similarity floor in [0.0, 1.0]",
                    ),
                    (
                        "--timeout-ms <n>",
                        "Interactive query timeout in ms (10-60000)",
                    ),
                    ("--restart", "Restart server service after saving"),
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned embeddings setup --mode ollama --restart"),
            footer: None,
        },
        "embeddings backfill" => Page {
            usage: &["embeddings backfill [--graph <name>] [--url <url>] [--json]"],
            about: "Wake the background embeddings indexer to backfill unembedded live memories.",
            sections: &[(
                "Options",
                &[
                    ("--graph <name>", "Target graph (default: default)"),
                    URL_ROW,
                    JSON_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned embeddings backfill"),
            footer: None,
        },
        "embeddings rebuild" => Page {
            usage: &["embeddings rebuild [--graph <name>] [--url <url>] [--json]"],
            about: "Clear existing vectors and queue a full async rebuild for the active model.",
            sections: &[(
                "Options",
                &[
                    ("--graph <name>", "Target graph (default: default)"),
                    URL_ROW,
                    JSON_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned embeddings rebuild"),
            footer: None,
        },
        "embeddings clear" => Page {
            usage: &["embeddings clear [--graph <name>] [--url <url>] [--json]"],
            about: "Remove all stored embeddings from PostgreSQL and RAM for the target graph.",
            sections: &[(
                "Options",
                &[
                    ("--graph <name>", "Target graph (default: default)"),
                    URL_ROW,
                    JSON_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned embeddings clear"),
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
                        (
                            "session-instructions",
                            "Session-start orientation context block",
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
                        ("embeddings", "Optional semantic embeddings in config.toml"),
                        ("learning", "Async learning master toggle (worker + engine)"),
                        (
                            "learning-corrections",
                            "1-shot explicit correction extraction",
                        ),
                        (
                            "learning-corroboration",
                            "Inferred candidate corroboration gate",
                        ),
                        (
                            "learning-consolidation",
                            "Background consolidation and dedup pass",
                        ),
                        ("learning-decay", "Type-specific knowledge decay curves"),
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
                        (
                            "session-instructions",
                            "Session-start orientation context block",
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
                        ("embeddings", "Optional semantic embeddings in config.toml"),
                        ("learning", "Async learning master toggle (worker + engine)"),
                        (
                            "learning-corrections",
                            "1-shot explicit correction extraction",
                        ),
                        (
                            "learning-corroboration",
                            "Inferred candidate corroboration gate",
                        ),
                        (
                            "learning-consolidation",
                            "Background consolidation and dedup pass",
                        ),
                        ("learning-decay", "Type-specific knowledge decay curves"),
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
                        (
                            "session-instructions",
                            "Session-start orientation context block",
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
                        ("embeddings", "Optional semantic embeddings in config.toml"),
                        ("learning", "Async learning master toggle (worker + engine)"),
                        (
                            "learning-corrections",
                            "1-shot explicit correction extraction",
                        ),
                        (
                            "learning-corroboration",
                            "Inferred candidate corroboration gate",
                        ),
                        (
                            "learning-consolidation",
                            "Background consolidation and dedup pass",
                        ),
                        ("learning-decay", "Type-specific knowledge decay curves"),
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
                        (
                            "inject-min-score",
                            "Minimum ranked score for prompt-time injection (0 disables)",
                        ),
                        ("strict-workspace", "Restrict recall to active workspace"),
                        (
                            "mid-turn-injection",
                            "Mid-turn hook injection (alias: mid-turn)",
                        ),
                        (
                            "session-instructions",
                            "Session-start orientation context block",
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
            about: "Connect one or all detected AI agent harnesses to Superaligned via MCP, ACLP lifecycle hooks, and managed memory rule files.",
            sections: &[(
                "Options",
                &[
                    ("--all", "Connect every detected agent harness"),
                    ("--list", "List supported harnesses and connection status"),
                    ("--json", "Output JSON (with --list)"),
                    URL_ROW,
                    ("--mcp-only", "Configure MCP only and skip ACLP hooks"),
                    (
                        "--no-instructions",
                        "Skip writing managed harness memory rule files",
                    ),
                    ("--aclp-url <url>", "ACLP worker endpoint URL"),
                    (
                        "--server-name <name>",
                        "ACLP server registry name (default: superaligned)",
                    ),
                    ("--dry-run", "Preview changes without writing files"),
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: Some(
                "On Personal Cloud no token is written: agents sign in with their own OAuth or go through `superaligned mcp <harness>`. On a self-hosted server SUPERALIGNED_TOKEN is written as a header.",
            ),
            example: Some("superaligned connect --all"),
            footer: None,
        },
        "disconnect" | "uninstall" => Page {
            usage: &["disconnect <harness|--all> [options]"],
            about: "Remove Superaligned MCP entries, ACLP lifecycle hooks, and managed memory rule files from one or all agent harnesses.",
            sections: &[(
                "Options",
                &[
                    ("--all", "Disconnect every connected agent harness"),
                    (
                        "--server-name <name>",
                        "ACLP server registry name (default: superaligned)",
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
                "import claude-memory [options]",
                "import <file>... [--graph <name>]",
            ],
            about: "Import existing OpenClaw memory files and session transcripts, Claude Code auto-memory, or local markdown and text files into a graph.",
            sections: &[
                (
                    "Sources",
                    &[
                        (
                            "openclaw",
                            "Import OpenClaw MEMORY.md, USER.md, and sessions",
                        ),
                        (
                            "claude-memory",
                            "Import Claude Code auto-memory from ~/.claude/projects",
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
                        JSON_ROW,
                        URL_ROW,
                        CONFIG_ROW,
                        HELP_ROW,
                    ],
                ),
            ],
            note: Some(
                "Run one source per invocation. With --json, --dry-run prints workspace counts and live runs stream NDJSON progress followed by a summary.",
            ),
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
            usage: &["service <install|uninstall|start|stop|restart|status> [options]"],
            about: "Install, start, stop, restart, inspect, or remove the background server and worker services (launchd on macOS, systemd on Linux, Task Scheduler on Windows). In cloud mode this manages only the worker.",
            sections: &[
                (
                    "Commands",
                    &[
                        ("install", "Install and start the background services"),
                        ("uninstall", "Stop and remove the background services"),
                        ("start", "Start the installed background services"),
                        ("stop", "Stop the running background services"),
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
                        "anthropic, openai, gemini-api, openrouter, ollama, lm-studio, cloud, passthrough, claude-code, codex, opencode, antigravity, pi, plasma, cursor, amp, goose, copilot",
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
                        "--session-instructions",
                        "Emit one-time session-start orientation (=true|=false)",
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
            note: Some(
                "On Personal Cloud the bridge uses your `superaligned login` session and refreshes it while it runs.",
            ),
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
                    (
                        "--fix",
                        "Install missing local PostgreSQL binaries and create or migrate the storage schema",
                    ),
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
        "remember" => Page {
            usage: &["remember <content|@file|-> [options]"],
            about: "Store a structured memory in the active graph without hand-crafting raw JSON.",
            sections: &[(
                "Options",
                &[
                    (
                        "--type <category>",
                        "Memory category (alias: --category, default: fact)",
                    ),
                    (
                        "--about <entity>",
                        "Typed entity ref, e.g. person:alice (alias: --entity)",
                    ),
                    ("--workspace <ws>", "Scope memory to a workspace"),
                    ("--tag <tag>", "Attach a tag (repeatable)"),
                    ("--tags <a,b,c>", "Attach comma-separated tags"),
                    ("--valid-at <iso>", "ISO-8601 validity start timestamp"),
                    ("--observed-at <iso>", "ISO-8601 observation timestamp"),
                    ("--session <key>", "Conversation or session key"),
                    (
                        "--source <text|url>",
                        "Provenance quote or http(s) URL (repeatable)",
                    ),
                    (
                        "--link <kind>:<id>",
                        "Link to a memory, e.g. supports:mem-1 (repeatable)",
                    ),
                    (
                        "--rel <type>:<target_id>",
                        "Add edge to existing node id (repeatable)",
                    ),
                    (
                        "--attr <k>=<v>",
                        "Structured attribute key=value (repeatable)",
                    ),
                    (
                        "--supersede-by-key",
                        "Supersede prior memories sharing entity + attributes",
                    ),
                    ("--if-absent", "Skip write if identical content exists"),
                    ("--idempotency-key <k>", "Optional batch idempotency key"),
                    ("--graph <name>", "Target graph (default: active graph)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: Some(
                "Pass - to read content from stdin or @path to read from a file. Multiple positional words are joined with spaces.",
            ),
            example: Some(
                "superaligned remember \"Orbit deploys via Coolify\" \\\n  --type decision --about project:orbit --workspace superaligned",
            ),
            footer: None,
        },
        "memory" => Page {
            usage: &["memory <action> [arguments] [options]"],
            about: "Store, inspect, list, search, update, correct, retract, link, and traverse memories.",
            sections: &[
                (
                    "Write",
                    &[
                        ("add <content>", "Store a memory (alias for remember)"),
                        ("update <id>", "Patch structured attributes or add links"),
                        (
                            "correct <old_id> <text>",
                            "Atomically write a correction, link, and retract old",
                        ),
                        ("restore <old_id>", "Bring back a memory that was replaced"),
                        ("retract <id>", "Retract a current memory with a reason"),
                        ("forget <id>", "Permanently erase a memory and its edges"),
                        ("link <from> <kind> <to>", "Add a typed edge between nodes"),
                    ],
                ),
                (
                    "Read",
                    &[
                        ("get <id>", "Inspect a single memory node"),
                        ("list", "List memories with optional filters"),
                        ("replaced", "Show recently replaced memories, old and new"),
                        ("search <query>", "Run BM25 lexical search over memories"),
                        ("neighbors <id>", "Walk connected nodes from a memory"),
                        (
                            "briefs",
                            "Dry-run list of stored task briefs and one-off orders",
                        ),
                    ],
                ),
                ("Options", &[HELP_ROW]),
            ],
            note: None,
            example: Some("superaligned memory list --about project:orbit --limit 10"),
            footer: Some("Run `superaligned memory <action> --help` for an action's options."),
        },
        "memory add" => Page {
            usage: &["memory add <content|@file|-> [options]"],
            about: "Store a structured memory in the active graph (same options as `superaligned remember`).",
            sections: &[(
                "Options",
                &[
                    (
                        "--type <category>",
                        "Memory category (alias: --category, default: fact)",
                    ),
                    (
                        "--about <entity>",
                        "Typed entity ref, e.g. person:alice (alias: --entity)",
                    ),
                    ("--workspace <ws>", "Scope memory to a workspace"),
                    ("--tag <tag>", "Attach a tag (repeatable)"),
                    ("--tags <a,b,c>", "Attach comma-separated tags"),
                    ("--valid-at <iso>", "ISO-8601 validity start timestamp"),
                    ("--observed-at <iso>", "ISO-8601 observation timestamp"),
                    ("--session <key>", "Conversation or session key"),
                    (
                        "--source <text|url>",
                        "Provenance quote or http(s) URL (repeatable)",
                    ),
                    (
                        "--link <kind>:<id>",
                        "Link to a memory, e.g. supports:mem-1 (repeatable)",
                    ),
                    (
                        "--rel <type>:<target_id>",
                        "Add edge to existing node id (repeatable)",
                    ),
                    (
                        "--attr <k>=<v>",
                        "Structured attribute key=value (repeatable)",
                    ),
                    (
                        "--supersede-by-key",
                        "Supersede prior memories sharing entity + attributes",
                    ),
                    ("--if-absent", "Skip write if identical content exists"),
                    ("--idempotency-key <k>", "Optional batch idempotency key"),
                    ("--graph <name>", "Target graph (default: active graph)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: Some(
                "Pass - to read content from stdin or @path to read from a file. Multiple positional words are joined with spaces.",
            ),
            example: Some("superaligned memory add \"Use Postgres 17\" --type decision"),
            footer: None,
        },
        "memory get" => Page {
            usage: &["memory get <id> [options]"],
            about: "Inspect a single memory node by id.",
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
            example: Some("superaligned memory get mem-abc123"),
            footer: None,
        },
        "memory replaced" => Page {
            usage: &["memory replaced [options]"],
            about: "Show memories that a newer one replaced, latest first: the old text, the new text, who changed it and why.",
            sections: &[(
                "Options",
                &[
                    ("--days <n>", "How many days to look back (default: 7)"),
                    ("--limit <n>", "Maximum memories to return (default: 20)"),
                    ("--offset <n>", "Number of memories to skip (default: 0)"),
                    ("--all", "Return all matching memories without pagination"),
                    ("--graph <name>", "Target graph (default: active graph)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned memory replaced --days 3"),
            footer: None,
        },
        "memory restore" => Page {
            usage: &["memory restore <old_id> [options]"],
            about: "Bring back a memory that was replaced. Its text becomes a new memory, which replaces the current version. The history stays.",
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
            example: Some("superaligned memory restore mem-old"),
            footer: None,
        },
        "memory list" => Page {
            usage: &["memory list [options]"],
            about: "List memories in a graph with optional category, entity, and workspace filters.",
            sections: &[(
                "Options",
                &[
                    (
                        "--type <category>",
                        "Filter by memory category (alias: --category)",
                    ),
                    ("--about <entity>", "Filter by entityRef (alias: --entity)"),
                    ("--workspace <ws>", "Filter by workspace"),
                    ("--limit <n>", "Maximum memories to return (default: 20)"),
                    ("--offset <n>", "Number of memories to skip (default: 0)"),
                    ("--all", "Return all matching memories without pagination"),
                    ("--graph <name>", "Target graph (default: active graph)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned memory list --workspace superaligned --limit 10"),
            footer: None,
        },
        "memory search" => Page {
            usage: &["memory search <query> [options]"],
            about: "Run BM25 lexical search over nodes in a graph.",
            sections: &[(
                "Options",
                &[
                    ("--limit <n>", "Maximum hits to return (default: 10)"),
                    ("--offset <n>", "Number of ranked hits to skip (default: 0)"),
                    ("--all", "Return all matching hits without pagination"),
                    ("--graph <name>", "Target graph (default: active graph)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned memory search \"coolify deploy\" --limit 5"),
            footer: None,
        },
        "memory update" => Page {
            usage: &["memory update <id> [options]"],
            about: "Patch structuredAttributes or append links on an existing memory in one atomic batch.",
            sections: &[(
                "Options",
                &[
                    (
                        "--attr <k>=<v>",
                        "Set structured attribute string value (repeatable)",
                    ),
                    (
                        "--unset <key>",
                        "Remove a structured attribute key (repeatable)",
                    ),
                    (
                        "--link <kind>:<id>",
                        "Append a memory link, e.g. supports:mem-2 (repeatable)",
                    ),
                    ("--graph <name>", "Target graph (default: active graph)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: Some(
                "Requires at least one --attr, --unset, or --link flag. To replace memory content, entity, or workspace, use `superaligned memory correct`.",
            ),
            example: Some("superaligned memory update mem-abc123 --attr owner=ada --unset draft"),
            footer: None,
        },
        "memory correct" => Page {
            usage: &["memory correct <old_id> <new_content|@file|-> [options]"],
            about: "Atomically write a correction memory, add a `corrects` edge to <old_id>, and retract <old_id>.",
            sections: &[(
                "Options",
                &[
                    (
                        "--type <category>",
                        "Category for new memory (alias: --category, default: correction)",
                    ),
                    ("--about <entity>", "Typed entity ref (alias: --entity)"),
                    ("--workspace <ws>", "Scope new memory to a workspace"),
                    (
                        "--reason <text>",
                        "Retraction reason (default: corrected by newer memory)",
                    ),
                    ("--keep-old", "Skip retracting <old_id>"),
                    ("--graph <name>", "Target graph (default: active graph)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned memory correct mem-old \"Orbit now deploys on Fly.io\""),
            footer: None,
        },
        "memory retract" => Page {
            usage: &["memory retract <id> [options]"],
            about: "Mark a current memory as retracted without erasing its history.",
            sections: &[(
                "Options",
                &[
                    ("--reason <text>", "Optional reason for retraction"),
                    ("--graph <name>", "Target graph (default: active graph)"),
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
        "memory briefs" => Page {
            usage: &["memory briefs [options]"],
            about: "List active principle, preference, correction, and constraint memories that read as subagent role briefs or one-off task orders. Read-only: nothing is retracted.",
            sections: &[(
                "Options",
                &[
                    ("--limit <n>", "Maximum memories to list (default: 20)"),
                    ("--graph <name>", "Target graph (default: active graph)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: Some(
                "Memories tagged role:<role> are skipped. Review the list, then retract with `superaligned memory retract <id>`.",
            ),
            example: Some("superaligned memory briefs --graph default --limit 50"),
            footer: None,
        },
        "memory forget" => Page {
            usage: &["memory forget <id> [options]"],
            about: "Permanently erase a memory node and its edges across all revisions.",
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
            example: Some("superaligned memory forget mem-abc123"),
            footer: None,
        },
        "memory link" => Page {
            usage: &["memory link <from_id> <kind> <to_id> [options]"],
            about: "Add a typed edge from one node to another.",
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
            example: Some("superaligned memory link mem-1 supports mem-2"),
            footer: None,
        },
        "memory neighbors" => Page {
            usage: &["memory neighbors <id> [options]"],
            about: "Traverse connected nodes around a memory or entity id.",
            sections: &[(
                "Options",
                &[
                    ("--hops <n>", "Maximum traversal depth"),
                    ("--limit <n>", "Maximum visited nodes"),
                    (
                        "--direction <dir>",
                        "Edge direction: outgoing, incoming, or both (default: both)",
                    ),
                    ("--graph <name>", "Target graph (default: active graph)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned memory neighbors mem-abc123 --hops 2 --limit 20"),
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
            about: "Manage knowledge graphs, schema profiles, nodes, edges, lexical search, structured queries, and traversal.",
            sections: &[
                (
                    "Graphs",
                    &[
                        ("list", "List all graphs and their schema bindings"),
                        (
                            "create <name>",
                            "Create a named graph (--schema takes a file or spec)",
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
                    "Schema",
                    &[(
                        "schema <action>",
                        "List, create, inspect, import, or bind schemas",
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
        "graph schema" => Page {
            usage: &["graph schema <action> [arguments] [options]"],
            about: "List, create, inspect, import, and bind YAML schema profiles for knowledge graphs.",
            sections: &[
                (
                    "Commands",
                    &[
                        ("list", "List schema profiles and revisions"),
                        ("create <profile>", "Create a schema profile"),
                        ("bind [graph] <schema>", "Bind a graph to a schema"),
                        ("get [graph]", "Inspect a graph's schema as YAML or JSON"),
                        (
                            "import [graph]",
                            "Import a YAML schema document into a profile",
                        ),
                    ],
                ),
                ("Options", &[HELP_ROW]),
            ],
            note: None,
            example: Some("superaligned graph schema get default"),
            footer: Some(
                "Run `superaligned graph schema <action> --help` for an action's options.",
            ),
        },
        "graph schema list" => Page {
            usage: &["graph schema list [options]"],
            about: "List schema profiles and their current revisions.",
            sections: &[(
                "Options",
                &[
                    ("--limit <n>", "Maximum profiles to return (default: 50)"),
                    ("--offset <n>", "Number of profiles to skip (default: 0)"),
                    ("--all", "Return all schema profiles without pagination"),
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
            usage: &["graph schema create <profile> [options]"],
            about: "Create a schema profile, optionally seeded from a YAML file or an existing graph.",
            sections: &[(
                "Options",
                &[
                    ("--file <path>", "Import schema YAML from a file or -"),
                    ("--from <graph>", "Clone the schema of an existing graph"),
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
        "graph schema get" => Page {
            usage: &["graph schema get [graph] [options]"],
            about: "Inspect the effective node and edge type definitions of a graph's schema.",
            sections: &[(
                "Options",
                &[
                    ("--graph <name>", "Graph name (default: active graph)"),
                    (
                        "--revision <integer>",
                        "Optional non-negative schema revision",
                    ),
                    ("--json", "Print JSON output instead of YAML"),
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned graph schema get default"),
            footer: None,
        },
        "graph schema import" => Page {
            usage: &["graph schema import [graph] [options]"],
            about: "Import a YAML schema document into a schema profile graph.",
            sections: &[(
                "Options",
                &[
                    (
                        "--graph <name>",
                        "Target schema graph (default: active graph)",
                    ),
                    ("--file <path>", "Import schema YAML from a file or -"),
                    (
                        "--input <@file|yaml|->",
                        "Pass schema YAML or JSON as @file, inline text, or -",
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
        "graph schema bind" => Page {
            usage: &["graph schema bind [graph] <schema> [options]"],
            about: "Bind a graph to a schema profile, a schema YAML file, or schemaless mode.",
            sections: &[(
                "Options",
                &[
                    (
                        "--graph <name>",
                        "Target graph name (default: active graph)",
                    ),
                    (
                        "--schema <file|spec>",
                        "Schema YAML file (imported as <graph>_schema), or default, none, <profile>, <profile>@<rev>, or JSON",
                    ),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned graph schema bind default coding_profile"),
            footer: None,
        },
        "playbooks" => Page {
            usage: &["playbooks [action] [options]"],
            about: "Inspect, verify, stale, remove, and measure cross-harness reuse for schema-driven structured playbooks.",
            sections: &[
                (
                    "Actions",
                    &[
                        ("list", "List playbooks in a graph (default action)"),
                        ("show <id>", "Show ordered steps, guards, and metadata"),
                        ("verify <id>", "Record a verified run and heal stale state"),
                        ("stale <id> [reason]", "Mark a playbook stale with a reason"),
                        ("remove <id>", "Close a playbook and its unshared steps"),
                        ("duplicates", "Group likely duplicate playbooks"),
                        (
                            "merge <keep-id> <dup-id>",
                            "Fold a duplicate into a kept playbook",
                        ),
                        ("reuse", "Show recall and cross-harness reuse metrics"),
                        (
                            "export-skills",
                            "Write verified playbooks as SKILL.md files",
                        ),
                    ],
                ),
                (
                    "Options",
                    &[
                        ("--graph <name>", "Target graph (default: active graph)"),
                        JSON_ROW,
                        URL_ROW,
                        CONFIG_ROW,
                        HELP_ROW,
                    ],
                ),
            ],
            note: Some("Run `superaligned playbooks <action> --help` for action options."),
            example: Some(
                "superaligned playbooks list --workspace billing\nsuperaligned playbooks show pb_1 --agent-format",
            ),
            footer: None,
        },
        "playbooks list" => Page {
            usage: &["playbooks [list] [options]"],
            about: "List structured playbooks or custom schema composite procedures.",
            sections: &[(
                "Options",
                &[
                    ("--graph <name>", "Target graph (default: active graph)"),
                    ("--workspace <name>", "Filter by workspace"),
                    (
                        "--lifecycle <state>",
                        "Filter lifecycle: active|stale|dormant|all",
                    ),
                    ("-q, --search <text>", "Filter by name, intent, or steps"),
                    ("--limit <1..200>", "Maximum playbooks to return"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned playbooks list --lifecycle active -q deploy"),
            footer: None,
        },
        "playbooks show" => Page {
            usage: &["playbooks show <id> [options]"],
            about: "Inspect a playbook's ordered step pipeline, inline guards, dependencies, custom properties, and verification state.",
            sections: &[(
                "Options",
                &[
                    ("--graph <name>", "Target graph (default: active graph)"),
                    (
                        "--agent-format",
                        "Print ready-to-paste [PLAYBOOK: ...] markdown block",
                    ),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned playbooks show pb_1 --agent-format"),
            footer: None,
        },
        "playbooks verify" => Page {
            usage: &["playbooks verify <id> [options]"],
            about: "Record a verified successful run for a playbook (increments success_count and self-heals stale back to active).",
            sections: &[(
                "Options",
                &[
                    ("--agent <name>", "Agent or harness name verifying the run"),
                    ("--note <text>", "Optional verification note"),
                    ("--graph <name>", "Target graph (default: active graph)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned playbooks verify pb_1 --agent claude-code"),
            footer: None,
        },
        "playbooks stale" => Page {
            usage: &["playbooks stale <id> [reason] [options]"],
            about: "Mark a playbook stale with an optional explanation so agents verify it before executing.",
            sections: &[(
                "Options",
                &[
                    ("--reason <text>", "Staleness reason (or pass positionally)"),
                    ("--agent <name>", "Agent or harness marking it stale"),
                    ("--graph <name>", "Target graph (default: active graph)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned playbooks stale pb_1 \"Migrated to PG 19\""),
            footer: None,
        },
        "playbooks remove" => Page {
            usage: &["playbooks remove <id> [options]"],
            about: "Close a playbook node and any unshared steps owned exclusively by it.",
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
            example: Some("superaligned playbooks remove pb_1"),
            footer: None,
        },
        "playbooks duplicates" => Page {
            usage: &["playbooks duplicates [options]"],
            about: "Group likely duplicate playbooks across names and workspaces by name and intent token overlap (Jaccard).",
            sections: &[(
                "Options",
                &[
                    (
                        "--threshold <0..1>",
                        "Minimum Jaccard similarity (default: 0.5)",
                    ),
                    ("--graph <name>", "Target graph (default: active graph)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned playbooks duplicates --threshold 0.4"),
            footer: None,
        },
        "playbooks merge" => Page {
            usage: &["playbooks merge <keep-id> <dup-id> [options]"],
            about: "Move outcome counters, guards, dependencies, and agents from a duplicate to the kept playbook, then close the duplicate and its unshared steps.",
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
            example: Some("superaligned playbooks merge pb_1 pb_2"),
            footer: None,
        },
        "playbooks reuse" => Page {
            usage: &["playbooks reuse [options]"],
            about: "Summarize recall volume, playbook recalls, per-agent activity, cross-harness reuse flows, and recent transfers.",
            sections: &[(
                "Options",
                &[
                    ("--days <1..90>", "Lookback window in days (default: 7)"),
                    ("--workspace <name>", "Filter by workspace"),
                    ("--limit <1..100>", "Max recent transfers (default: 25)"),
                    ("--graph <name>", "Target graph (default: active graph)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: None,
            example: Some("superaligned playbooks reuse --days 14 --workspace billing"),
            footer: None,
        },
        "playbooks export-skills" => Page {
            usage: &["playbooks export-skills [options]"],
            about: "Write one Claude Code SKILL.md per active playbook verified at least N times.",
            sections: &[(
                "Options",
                &[
                    ("--min-verified <n>", "Minimum verified runs (default: 1)"),
                    (
                        "--out <dir>",
                        "Skills directory (default: ./.claude/skills)",
                    ),
                    ("--workspace <name>", "Only playbooks for this workspace"),
                    ("--graph <name>", "Target graph (default: active graph)"),
                    JSON_ROW,
                    URL_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: Some("Existing SKILL.md files not written by this command are left untouched."),
            example: Some(
                "superaligned playbooks export-skills --min-verified 2 --out ~/.claude/skills",
            ),
            footer: None,
        },
        "login" => Page {
            usage: &["login [options]"],
            about: "Sign in to Superaligned Personal Cloud in the browser and save the session in ~/.superaligned/cloud.json. Without a browser, or over SSH, it shows a page and a code to approve on any device.",
            sections: &[(
                "Options",
                &[
                    (
                        "--url <url>",
                        "Cloud server URL (default: https://app.superaligned.to)",
                    ),
                    (
                        "--token <token>",
                        "Authenticate with an existing Personal API token",
                    ),
                    ("--token-stdin", "Read a Personal API token from stdin"),
                    (
                        "--name <label>",
                        "Device label shown when you approve the login",
                    ),
                    ("--graph <name>", "Set the default graph after login"),
                    (
                        "--no-browser",
                        "Print the sign-in URL without launching a browser",
                    ),
                    HELP_ROW,
                ],
            )],
            note: Some(
                "The session refreshes itself and is stored with 0600 permissions, separate from config.toml. Use --token or --token-stdin in CI.",
            ),
            example: Some("superaligned login"),
            footer: None,
        },
        "logout" => Page {
            usage: &["logout"],
            about: "Switch to local mode first when local config exists, revoke the Personal Cloud session or token on the server, disconnect harnesses that still use it, and remove ~/.superaligned/cloud.json.",
            sections: &[("Options", &[HELP_ROW])],
            note: Some("Local OSS configuration and data are left untouched."),
            example: Some("superaligned logout"),
            footer: None,
        },
        "status" => Page {
            usage: &["status [options]"],
            about: "Show active mode (local or cloud), target URL, cloud sign-in state, active override if any, and server and worker health.",
            sections: &[("Options", &[URL_ROW, JSON_ROW, CONFIG_ROW, HELP_ROW])],
            note: Some("Use `superaligned use local|cloud` to switch the active mode."),
            example: Some("superaligned status"),
            footer: None,
        },
        "use" => Page {
            usage: &[
                "use [--json]",
                "use local [--all] [--json]",
                "use cloud [--migrate] [--url <url>] [--all] [--json]",
            ],
            about: "Print the active mode and URL, or switch between Local and Personal Cloud mode, updating worker.toml and reconnecting harnesses.",
            sections: &[(
                "Options",
                &[
                    (
                        "--migrate",
                        "Migrate local graphs to Cloud before switching (with `use cloud`)",
                    ),
                    (
                        "--url <url>",
                        "Cloud server URL when signing in (with `use cloud`)",
                    ),
                    (
                        "--token <token>",
                        "Personal API token when signing in (with `use cloud`)",
                    ),
                    (
                        "--token-stdin",
                        "Read a Personal API token from stdin (with `use cloud`)",
                    ),
                    (
                        "--no-browser",
                        "Print sign-in URL without launching a browser",
                    ),
                    (
                        "--all",
                        "Reconnect every detected harness instead of only connected ones",
                    ),
                    JSON_ROW,
                    CONFIG_ROW,
                    HELP_ROW,
                ],
            )],
            note: Some(
                "Switching to local keeps saved Cloud credentials with active=false so switching back needs no re-login.",
            ),
            example: Some("superaligned use cloud --migrate"),
            footer: None,
        },
        "migrate" => Page {
            usage: &["migrate cloud [options]"],
            about: "Migrate local memory graphs, entities, playbooks, custom schemas, and edges losslessly to Superaligned Personal Cloud with resumable checkpoints.",
            sections: &[
                (
                    "Targets",
                    &[("cloud", "Migrate local graphs to Superaligned Cloud")],
                ),
                ("Options", &[CONFIG_ROW, HELP_ROW]),
            ],
            note: Some(
                "Migration is idempotent, resumable via --resume, and always preserves the local database.",
            ),
            example: Some("superaligned migrate cloud --dry-run"),
            footer: Some("Run `superaligned migrate cloud --help` for options."),
        },
        "migrate cloud" => Page {
            usage: &["migrate cloud [options]"],
            about: "Plan and execute a lossless, resumable, idempotent migration from your local Superaligned server to Superaligned Cloud.",
            sections: &[(
                "Options",
                &[
                    ("--dry-run", "Compute exact diff without mutating Cloud"),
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
                        "Include dormant, retracted, and expired history",
                    ),
                    (
                        "--scrub-pii",
                        "Request server-side PII scrubbing on write batches",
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
                    ("--workspace <name>", "Optional workspace scope"),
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
                    ("--workspace <name>", "Optional workspace scope filter"),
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
        "remember",
        "memory",
        "memory add",
        "memory get",
        "memory list",
        "memory replaced",
        "memory restore",
        "memory search",
        "memory update",
        "memory correct",
        "memory retract",
        "memory forget",
        "memory briefs",
        "memory link",
        "memory neighbors",
        "entity",
        "entity add",
        "entity get",
        "entity list",
        "entity link",
        "entity close",
        "graph",
        "graph use",
        "graph current",
        "graph stats",
        "graph gc",
        "graph schema",
        "graph schema list",
        "graph schema create",
        "graph schema get",
        "graph schema import",
        "graph schema bind",
        "playbooks",
        "playbooks list",
        "playbooks show",
        "playbooks verify",
        "playbooks stale",
        "playbooks remove",
        "playbooks duplicates",
        "playbooks merge",
        "playbooks reuse",
        "playbooks export-skills",
        "events",
        "events emit",
        "events list",
        "events usage",
        "login",
        "logout",
        "status",
        "use",
        "migrate",
        "migrate cloud",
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
