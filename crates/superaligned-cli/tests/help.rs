use std::path::PathBuf;
use std::process::Output;

type R<T = ()> = Result<T, Box<dyn std::error::Error + Send + Sync>>;

const SECTIONS: [&str; 5] = ["Usage:", "Memory:", "Set up:", "Look after:", "More:"];

const COMMANDS: &[&str] = &[
    "recall",
    "search",
    "remember",
    "correct",
    "forget",
    "list",
    "show",
    "init",
    "login",
    "logout",
    "use",
    "connect",
    "disconnect",
    "import",
    "export",
    "status",
    "doctor",
    "update",
    "start",
    "stop",
    "tidy",
    "config",
    "graph",
    "playbook",
];

const SUBCOMMANDS: &[&[&str]] = &[
    &["config", "learning"],
    &["config", "embeddings"],
    &["config", "provider"],
    &["config", "provider", "add"],
    &["graph", "show"],
    &["graph", "rename"],
    &["graph", "schema", "show"],
    &["graph", "schema", "use"],
    &["playbook", "worked"],
    &["serve"],
    &["service"],
    &["worker"],
    &["mcp"],
    &["memory", "list"],
    &["playbooks", "stale"],
    &["worker", "status"],
    &["worker", "setup"],
    &["worker", "check"],
    &["worker", "logs"],
    &["worker", "retry"],
    &["graph", "list"],
    &["graph", "create"],
    &["graph", "get"],
    &["graph", "delete"],
    &["graph", "stats"],
    &["graph", "use"],
    &["graph", "current"],
    &["graph", "schema"],
    &["graph", "schema", "list"],
    &["graph", "schema", "create"],
    &["graph", "schema", "get"],
    &["graph", "schema", "import"],
    &["graph", "schema", "bind"],
    &["graph", "nodes", "list"],
    &["graph", "node", "get"],
    &["graph", "node", "erase"],
    &["graph", "edges", "list"],
    &["graph", "edge", "get"],
    &["graph", "apply"],
    &["graph", "search", "lexical"],
    &["graph", "query"],
    &["graph", "traverse"],
    &["hook"],
];

fn home(tag: &str) -> R<PathBuf> {
    let dir = std::env::temp_dir().join(format!(
        "superaligned-help-{tag}-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir)?;
    Ok(dir)
}

fn run_cli(home: &PathBuf, args: &[&str]) -> R<Output> {
    Ok(
        superaligned_cli::platform::command(env!("CARGO_BIN_EXE_superaligned"))
            .args(args)
            .env("HOME", home)
            .env("USERPROFILE", home)
            .env("XDG_CONFIG_HOME", home.join("config"))
            .env("XDG_DATA_HOME", home.join("data"))
            .env("SUPERALIGNED_NO_UPDATE_CHECK", "1")
            .env_remove("NO_COLOR")
            .output()?,
    )
}

fn text(home: &PathBuf, args: &[&str]) -> R<String> {
    let out = run_cli(home, args)?;
    assert!(
        out.status.success(),
        "{args:?}: {:?} stderr={}",
        out.status,
        String::from_utf8_lossy(&out.stderr)
    );
    assert!(
        out.stderr.is_empty(),
        "{args:?} wrote to stderr: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    let out = String::from_utf8(out.stdout)?;
    assert!(out.lines().any(|l| l == "Usage:"), "{args:?}: no Usage:");
    Ok(out)
}

#[test]
fn top_level_has_every_section_and_command() -> R {
    let h = home("top")?;
    for flag in ["--help", "-h", "help"] {
        let out = text(&h, &[flag])?;
        for section in SECTIONS {
            assert!(
                out.lines().any(|l| l == section),
                "{flag}: missing {section}\n{out}"
            );
        }
        for &cmd in COMMANDS {
            assert!(
                out.lines().any(|l| l.trim_start().starts_with(cmd)),
                "{flag}: missing {cmd}\n{out}"
            );
        }
    }
    let _ = std::fs::remove_dir_all(&h);
    Ok(())
}

#[test]
fn every_command_and_subcommand_answers_help_within_80_columns_and_no_ansi() -> R {
    let h = home("all")?;
    let mut pages = vec![("--help".to_owned(), text(&h, &["--help"])?)];
    for &cmd in COMMANDS {
        for flag in ["--help", "-h"] {
            let out = text(&h, &[cmd, flag])?;
            assert!(
                out.contains(&format!("superaligned {cmd}")),
                "{cmd} {flag}\n{out}"
            );
            assert!(out.contains("Options:"), "{cmd} {flag}\n{out}");
            pages.push((format!("{cmd} {flag}"), out));
        }
        let via_help = text(&h, &["help", cmd])?;
        assert!(
            via_help.contains(&format!("superaligned {cmd}")),
            "help {cmd}\n{via_help}"
        );
        pages.push((format!("help {cmd}"), via_help));
    }
    for &sub in SUBCOMMANDS {
        let mut with_flag = sub.to_vec();
        with_flag.push("--help");
        let out = text(&h, &with_flag)?;
        assert!(out.contains("Options:"), "{sub:?}\n{out}");
        pages.push((sub.join(" "), out));

        let mut via_help = vec!["help"];
        via_help.extend_from_slice(sub);
        let out_help = text(&h, &via_help)?;
        assert!(out_help.contains("Options:"), "help {sub:?}\n{out_help}");
        pages.push((format!("help {}", sub.join(" ")), out_help));
    }

    for (label, out) in pages {
        assert!(!out.contains('\x1b'), "{label}: ANSI leaked when piped");
        for line in out.lines() {
            assert!(
                line.chars().count() <= 80,
                "{label}: {} cols: {line}",
                line.chars().count()
            );
        }
    }

    assert_eq!(std::fs::read_dir(&h)?.count(), 0, "help touched HOME");
    let _ = std::fs::remove_dir_all(&h);
    Ok(())
}

#[test]
fn short_and_long_version_flags_match() -> R {
    let h = home("ver")?;
    let expected = format!("superaligned {}\n", env!("CARGO_PKG_VERSION"));
    for flag in ["-V", "--version"] {
        let out = run_cli(&h, &[flag])?;
        assert!(out.status.success(), "{flag}");
        assert!(out.stderr.is_empty(), "{flag} stderr not empty");
        assert_eq!(String::from_utf8(out.stdout)?, expected);
    }
    let _ = std::fs::remove_dir_all(&h);
    Ok(())
}
