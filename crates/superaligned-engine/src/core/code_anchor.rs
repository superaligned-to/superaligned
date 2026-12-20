const MAX_ANCHORS: usize = 8;

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CodeAnchors {
    pub paths: Vec<String>,
    pub symbols: Vec<String>,
}

impl CodeAnchors {
    #[must_use]
    pub fn is_empty(&self) -> bool {
        self.paths.is_empty()
    }
}

#[must_use]
pub fn code_anchors(text: &str) -> CodeAnchors {
    let mut out = CodeAnchors::default();
    for tok in text.split(|c: char| {
        c.is_whitespace()
            || matches!(
                c,
                ',' | ';' | '(' | ')' | '[' | ']' | '<' | '>' | '"' | '\''
            )
    }) {
        if let Some(p) = code_path(tok) {
            push(&mut out.paths, p);
        }
    }
    if out.paths.is_empty() {
        return out;
    }
    for (i, span) in text.split('`').enumerate() {
        if i % 2 == 1
            && let Some(s) = code_symbol(span)
        {
            push(&mut out.symbols, s);
        }
    }
    out
}

fn push(list: &mut Vec<String>, v: String) {
    if list.len() < MAX_ANCHORS && !list.contains(&v) {
        list.push(v);
    }
}

fn code_path(tok: &str) -> Option<String> {
    let tok = tok.trim_matches(|c: char| matches!(c, '`' | '*' | '{' | '}'));
    let tok = tok.trim_end_matches(['.', ':', '!', '?']);
    if tok.contains("://")
        || tok.starts_with(['/', '~', '-'])
        || tok.starts_with("./")
        || tok.starts_with("..")
    {
        return None;
    }
    let path = tok
        .split_once(':')
        .filter(|(_, rest)| {
            rest.split(':')
                .all(|n| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
        })
        .map_or(tok, |(p, _)| p);
    if !path.contains('/')
        || !path
            .bytes()
            .all(|b| b.is_ascii_alphanumeric() || matches!(b, b'/' | b'_' | b'-' | b'.'))
        || path
            .split('/')
            .any(|seg| seg.is_empty() || seg == "." || seg == "..")
    {
        return None;
    }
    let file = path.rsplit('/').next()?;
    let (stem, ext) = file.rsplit_once('.')?;
    let ext_ok = (1..=8).contains(&ext.len())
        && ext.bytes().all(|b| b.is_ascii_alphanumeric())
        && ext.bytes().any(|b| b.is_ascii_alphabetic());
    (!stem.is_empty() && ext_ok).then(|| path.to_owned())
}

fn code_symbol(span: &str) -> Option<String> {
    let s = span.trim();
    let called = s.ends_with("()");
    let s = s.trim_end_matches("()");
    let s = s.rsplit("::").next()?;
    let mut chars = s.chars();
    let first = chars.next()?;
    if !(first.is_ascii_alphabetic() || first == '_')
        || !s.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
        || s.len() < 3
    {
        return None;
    }
    let camel = s.chars().skip(1).any(|c| c.is_ascii_uppercase())
        && s.chars().any(|c| c.is_ascii_lowercase());
    (called || s.contains('_') || camel).then(|| s.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_anchor_extracts_paths_and_symbols() {
        let a = code_anchors(
            "Retries live in `crates/engine/src/retry.rs:42` via `run_update()` and `backoffMs`; see src/x.ts.",
        );
        assert_eq!(a.paths, vec!["crates/engine/src/retry.rs", "src/x.ts"]);
        assert_eq!(a.symbols, vec!["run_update", "backoffMs"]);
    }

    #[test]
    fn code_anchor_skips_urls_absolute_and_home_paths() {
        let a = code_anchors(
            "See https://example.com/a/b.html, /etc/hosts.conf, ~/notes/todo.md, ./a/b.rs, ../up/x.rs, ..hidden/x.rs, -flag/x.rs and and/or 1/2.5",
        );
        assert!(a.is_empty());
        assert!(a.symbols.is_empty());
    }

    #[test]
    fn code_anchor_extracts_dot_prefixed_repo_paths() {
        let a = code_anchors(
            "Workflow `.github/workflows/ui.yml:12` and `.cargo/config.toml` run checks.",
        );
        assert_eq!(
            a.paths,
            vec![".github/workflows/ui.yml", ".cargo/config.toml"]
        );
        assert!(a.symbols.is_empty());
    }

    #[test]
    fn code_anchor_keeps_symbols_only_with_a_path() {
        let a = code_anchors("Call `run_update()` when ready");
        assert!(a.is_empty());
        assert!(a.symbols.is_empty());
    }

    #[test]
    fn code_anchor_ignores_plain_words_and_qualifies_paths() {
        let a = code_anchors("In `src/lib.rs` use `Store::open_pool` not `pool` or `Vec<u8>`.");
        assert_eq!(a.paths, vec!["src/lib.rs"]);
        assert_eq!(a.symbols, vec!["open_pool"]);
    }
}
