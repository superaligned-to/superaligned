use memory_core::js_json::JsonValue;

const LEGACY_SCRIPT: &str = "nevermem-hook.mjs";

const LEGACY_SUBS: [&str; 4] = [
    "session-start",
    "user-prompt-recall",
    "post-tool-observe",
    "session-end",
];

pub fn is_legacy_plugin(raw: &str) -> bool {
    raw.split("HOOK_MODULE = \"").skip(1).any(|rest| {
        rest.split('"')
            .next()
            .is_some_and(|p| p.rsplit('/').next() == Some(LEGACY_SCRIPT))
    })
}

pub fn tokenize(cmd: &str) -> Vec<String> {
    let c: Vec<char> = cmd.chars().collect();
    let mut out = Vec::new();
    let mut i = 0;
    while i < c.len() {
        if c[i].is_whitespace() {
            i += 1;
            continue;
        }
        let mut tok = String::new();
        while i < c.len() && !c[i].is_whitespace() {
            let q = c[i];
            if q == '"' || q == '\'' {
                i += 1;
                while i < c.len() && c[i] != q {
                    tok.push(c[i]);
                    i += 1;
                }
                i += 1;
                continue;
            }
            tok.push(q);
            i += 1;
        }
        out.push(tok);
    }
    out
}

pub fn tokens_of(hook: &JsonValue) -> Vec<String> {
    let mut out = Vec::new();
    if let Some(JsonValue::String(cmd)) = hook.get("command") {
        out.extend(tokenize(cmd));
    }
    if let Some(JsonValue::Array(args)) = hook.get("args") {
        out.extend(args.iter().filter_map(|a| a.as_str().map(str::to_owned)));
    }
    out
}

fn base(p: &str) -> &str {
    p.rsplit('/').next().unwrap_or(p)
}

fn known_legacy_target(target: &str) -> bool {
    LEGACY_SUBS.contains(&target)
        || super::plan::HARNESS_IDS.contains(&target)
        || [
            "SessionStart",
            "UserPromptSubmit",
            "PostToolUse",
            "SessionEnd",
        ]
        .contains(&target)
}

fn is_legacy_name(name: &str) -> bool {
    name.strip_prefix("nevermem:")
        .is_some_and(known_legacy_target)
}

fn is_legacy_marker(marker: &str) -> bool {
    marker
        .strip_prefix("#nevermem-native:")
        .is_some_and(known_legacy_target)
}

pub fn is_legacy_handler(hook: &JsonValue) -> bool {
    if hook
        .get("name")
        .and_then(JsonValue::as_str)
        .is_some_and(|name| is_legacy_name(name) || is_legacy_marker(name))
        || hook
            .get("command")
            .and_then(JsonValue::as_str)
            .is_some_and(is_legacy_marker)
    {
        return true;
    }
    let t = tokens_of(hook);
    if t.iter().any(|x| base(x) == LEGACY_SCRIPT) {
        return true;
    }
    t.windows(3).any(|w| {
        matches!(base(&w[0]), "memory" | "nevermem")
            && w[1] == "hook"
            && LEGACY_SUBS.contains(&w[2].as_str())
    })
}

pub fn is_adapter_handler(hook: &JsonValue) -> bool {
    tokens_of(hook).iter().any(|x| base(x) == "aclp-hook.mjs")
}

#[cfg(test)]
mod tests {
    use super::*;

    fn hook(cmd: &str, args: &[&str]) -> JsonValue {
        let mut o = vec![("command".to_owned(), JsonValue::String(cmd.to_owned()))];
        if !args.is_empty() {
            o.push((
                "args".to_owned(),
                JsonValue::Array(
                    args.iter()
                        .map(|a| JsonValue::String((*a).to_owned()))
                        .collect(),
                ),
            ));
        }
        JsonValue::Object(o)
    }

    #[test]
    fn legacy_plugins_require_the_known_module_identity() {
        assert!(is_legacy_plugin(
            "const HOOK_MODULE = \"/opt/x/hooks/nevermem-hook.mjs\";"
        ));
        assert!(!is_legacy_plugin(
            "join(d, \"harness-cache.json\"); post(\"/v1/observe\")"
        ));
        assert!(!is_legacy_plugin("export default { id: \"mine\" };"));
        assert!(!is_legacy_plugin(
            "const HOOK_MODULE = \"/opt/x/hooks/nevermem-access.mjs\";"
        ));
    }

    #[test]
    fn legacy_handlers_cover_every_written_form() {
        assert!(is_legacy_handler(&hook(
            "node",
            &["/opt/hooks/nevermem-hook.mjs", "session-start"]
        )));
        assert!(is_legacy_handler(&hook(
            "MEMORY_HARNESS_CONFIG='/h/.memory/a.json' node \"/opt/hooks/nevermem-hook.mjs\" session-end",
            &[]
        )));
        assert!(is_legacy_handler(&hook(
            "/usr/local/bin/nevermem",
            &["hook", "user-prompt-recall"]
        )));
        assert!(is_legacy_handler(&hook(
            "\"/usr/local/bin/nevermem\" hook post-tool-observe",
            &[]
        )));
        assert!(!is_legacy_handler(&hook("/usr/bin/lint", &["--fix"])));
        assert!(!is_legacy_handler(&hook(
            "node",
            &["/h/.config/aclp/bin/aclp-hook.mjs"]
        )));
        assert!(is_adapter_handler(&hook(
            "node '/h/.config/aclp/bin/aclp-hook.mjs' --harness codex",
            &[]
        )));
    }

    #[test]
    fn ownership_names_and_markers_are_exact_and_bounded() {
        assert!(is_legacy_handler(&JsonValue::Object(vec![(
            "name".to_owned(),
            JsonValue::String("nevermem:claude-code".to_owned()),
        )])));
        assert!(is_legacy_handler(&hook("#nevermem-native:codex", &[])));
        assert!(!is_legacy_handler(&JsonValue::Object(vec![(
            "name".to_owned(),
            JsonValue::String("nevermem:other".to_owned()),
        )])));
        assert!(!is_legacy_handler(&hook("#nevermem-native:foreign", &[])));
        assert!(!is_legacy_handler(&hook(
            "/usr/local/bin/nevermem",
            &["--version"]
        )));
    }
}
