use crate::args::strip_config;

const COMMANDS: &[(&str, &str)] = &[
    ("consolidate", "tidy"),
    ("embeddings", "config embeddings"),
    ("graph current", "graph use"),
    ("graph gc", "tidy"),
    ("graph get", "graph show"),
    ("graph node erase", "forget <id>"),
    ("graph node get", "show <id>"),
    ("graph nodes list", "list"),
    ("graph ontology", "graph schema"),
    ("graph ontology bind", "graph schema use"),
    ("graph ontology get", "graph schema show"),
    ("graph query", "list"),
    ("graph schema bind", "graph schema use"),
    ("graph schema get", "graph schema show"),
    ("graph search lexical", "search"),
    ("graph stats", "graph show"),
    ("graph traverse", "show <id> --related"),
    ("install", "connect"),
    ("memory add", "remember"),
    ("memory correct", "correct"),
    ("memory forget", "forget"),
    ("memory get", "show <id>"),
    ("memory list", "list"),
    ("memory neighbors", "show <id> --related"),
    ("memory replaced", "list --replaced"),
    ("memory search", "search"),
    ("migrate cloud", "use cloud --copy"),
    ("pack export", "export --pack"),
    ("pack import", "import <file>"),
    ("playbooks", "playbook"),
    ("playbooks duplicates", "tidy"),
    ("playbooks export-skills", "playbook export"),
    ("playbooks merge", "tidy --merge"),
    ("playbooks remove", "playbook delete"),
    ("playbooks reuse", "playbook stats"),
    ("playbooks stale", "playbook outdated"),
    ("playbooks verify", "playbook worked"),
    ("serve", "start --here"),
    ("service install", "start"),
    ("service restart", "start --again"),
    ("service start", "start"),
    ("service status", "status"),
    ("service stop", "stop"),
    ("service uninstall", "stop --remove"),
    ("worker check", "doctor"),
    ("worker logs", "status --logs"),
    ("worker retry", "doctor --retry"),
    ("worker setup", "config learning"),
    ("worker status", "status"),
];

const FLAGS: &[(&str, &str)] = &[
    ("--mcp-only", "--tools-only"),
    ("--migrate", "--copy"),
    ("--no-instructions", "--no-rules"),
    ("--passthrough", "--no-model"),
    ("--scrub-pii", "--remove-personal-data"),
    ("--supersede-by-key", "--replace-same"),
    ("--workspace", "--project"),
];

fn new_flag(token: &str) -> Option<(&'static str, &'static str)> {
    let name = token.split('=').next().unwrap_or(token);
    FLAGS.iter().find(|(old, _)| *old == name).copied()
}

pub fn flags(argv: Vec<String>) -> Vec<String> {
    if matches!(argv.first().map(String::as_str), Some("hook" | "mcp")) {
        return argv;
    }
    let end = argv.iter().position(|a| a == "--").unwrap_or(argv.len());
    argv.into_iter()
        .enumerate()
        .map(|(i, token)| match new_flag(&token) {
            Some((old, new)) if i < end => token.replacen(old, new, 1),
            _ => token,
        })
        .collect()
}

fn new_command(argv: &[String]) -> Option<(&'static str, &'static str)> {
    let words = argv
        .iter()
        .take_while(|a| !a.starts_with('-'))
        .take(3)
        .flat_map(|a| a.split(['-', '_']))
        .collect::<Vec<_>>();
    (1..=words.len()).rev().find_map(|n| {
        let head = words[..n].join(" ");
        COMMANDS
            .iter()
            .find(|(old, _)| old.replace('-', " ") == head)
            .copied()
    })
}

pub fn notice(argv: &[String]) -> Option<String> {
    let (_, argv) = strip_config(argv).ok()?;
    if matches!(argv.first().map(String::as_str), Some("hook" | "mcp")) {
        return None;
    }
    let command = new_command(&argv);
    let mut parts: Vec<String> = command
        .iter()
        .map(|(old, new)| format!("`superaligned {old}` is now `superaligned {new}`"))
        .collect();
    let mut seen = Vec::new();
    for (old, new) in argv
        .iter()
        .take_while(|a| *a != "--")
        .filter_map(|a| new_flag(a))
    {
        if !seen.contains(&old) {
            seen.push(old);
            parts.push(format!("`{old}` is now `{new}`"));
        }
    }
    (!parts.is_empty()).then(|| parts.join(", "))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::strs;

    #[test]
    fn old_flags_become_the_new_ones_except_in_text_and_hook_calls() {
        assert_eq!(
            flags(strs(&["recall", "--workspace=app", "--workspace", "x"])),
            strs(&["recall", "--project=app", "--project", "x"])
        );
        assert_eq!(
            flags(strs(&["remember", "--", "--workspace"])),
            strs(&["remember", "--", "--workspace"])
        );
        assert_eq!(
            flags(strs(&["hook", "codex", "--workspace"])),
            strs(&["hook", "codex", "--workspace"])
        );
        assert_eq!(
            flags(strs(&["recall", "--workspaces"])),
            strs(&["recall", "--workspaces"])
        );
    }

    #[test]
    fn a_notice_names_the_new_command_and_flags_in_one_line() {
        assert_eq!(
            notice(&strs(&["--config", "c.toml", "memory", "list"])).as_deref(),
            Some("`superaligned memory list` is now `superaligned list`")
        );
        assert_eq!(
            notice(&strs(&["memory", "get", "m1", "--workspace", "a"])).as_deref(),
            Some(
                "`superaligned memory get` is now `superaligned show <id>`, `--workspace` is now `--project`"
            )
        );
        assert_eq!(
            notice(&strs(&["playbooks", "export-skills", "--dir", "d"])).as_deref(),
            Some("`superaligned playbooks export-skills` is now `superaligned playbook export`")
        );
        assert_eq!(
            notice(&strs(&["graph_gc", "default"])).as_deref(),
            Some("`superaligned graph gc` is now `superaligned tidy`")
        );
    }

    #[test]
    fn new_commands_and_calls_from_agents_get_no_notice() {
        for argv in [
            &["list", "--project", "a"][..],
            &["memory", "retract", "m1"],
            &["memory", "restore", "m1"],
            &["hook", "codex", "install"],
            &["mcp", "--workspace", "a"],
            &["status"],
            &[],
        ] {
            assert_eq!(notice(&strs(argv)), None, "{argv:?}");
        }
    }
}
