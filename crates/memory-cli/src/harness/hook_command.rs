use memory_core::js_json::JsonValue;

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

pub fn is_adapter_handler(hook: &JsonValue) -> bool {
    tokens_of(hook)
        .iter()
        .any(|x| x.rsplit('/').next() == Some("aclp-hook.mjs"))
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
    fn adapter_handlers_are_found_in_command_and_args() {
        assert!(!is_adapter_handler(&hook("/usr/bin/lint", &["--fix"])));
        assert!(is_adapter_handler(&hook(
            "node",
            &["/h/.config/aclp/bin/aclp-hook.mjs"]
        )));
        assert!(is_adapter_handler(&hook(
            "node '/h/.config/aclp/bin/aclp-hook.mjs' --harness codex",
            &[]
        )));
    }
}
