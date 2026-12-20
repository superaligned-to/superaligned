const ROLES: &[&str] = &[
    "reviewer",
    "builder",
    "conductor",
    "orchestrator",
    "planner",
    "verifier",
    "coordinator",
    "subagent",
];

const MARKERS: &[&str] = &[
    "you work for",
    "squad lead",
    "as a subagent",
    "operational context",
    "computed task",
    "workflow script",
    "workflow harness",
    "merge target",
    "plan steps",
    "this session",
    "this run",
    "this task",
    "this card",
    "your card",
    "card worktree",
    "card branch",
    "beyond the card",
    "outside the card",
    "the card is merged",
    "this ticket",
    "this squad",
    "this review",
    "this mission",
    "squads/wt",
];

const TMP_CONTEXT: &[&str] = &[
    "worktree",
    "squad",
    "subagent",
    "/wt/",
    "/tgt/",
    "/agents/",
    "cargo_target_dir",
    "checkout",
];

const SCOPES: &[&str] = &[
    "task", "tasks", "session", "sessions", "run", "runs", "review", "reviews",
];

const NON_TICKET: &[&str] = &[
    "AES", "CSS", "CVE", "ECDSA", "ES", "HTTP", "ISO", "JSX", "MD", "PEP", "RFC", "RSA", "SHA",
    "SQL", "TLS", "TSX", "UTF",
];

#[must_use]
pub fn is_task_brief(content: &str) -> bool {
    let text = content.to_lowercase();
    MARKERS.iter().any(|m| has_phrase(&text, m))
        || ephemeral_tmp_path(&text)
        || assigns_role(&text)
        || scoped_imperative(&text)
        || content
            .split(|c: char| c.is_whitespace() || ",;()[]`\"'".contains(c))
            .any(task_ref)
        || (text.contains("never push") && text.contains("open a pr"))
}

fn ephemeral_tmp_path(text: &str) -> bool {
    text.contains("/tmp/") && TMP_CONTEXT.iter().any(|ctx| text.contains(ctx))
}

fn has_phrase(text: &str, phrase: &str) -> bool {
    let word = |c: Option<char>| c.is_some_and(char::is_alphanumeric);
    let (head, tail) = (
        word(phrase.chars().next()),
        word(phrase.chars().next_back()),
    );
    text.match_indices(phrase).any(|(i, _)| {
        !(head && word(text[..i].chars().next_back()))
            && !(tail && word(text[i + phrase.len()..].chars().next()))
    })
}

fn assigns_role(text: &str) -> bool {
    ROLES.iter().any(|r| {
        [
            format!("you are the {r}"),
            format!("you are a {r}"),
            format!("{r} role"),
            format!("{r} brief"),
            format!("{r} instructions"),
            format!("{r} of "),
            format!("{r}:"),
        ]
        .iter()
        .any(|p| has_phrase(text, p))
    })
}

fn scoped_imperative(text: &str) -> bool {
    text.split(['.', ',', ';', ':', '\n']).any(|clause| {
        let clause = clause.trim();
        (clause.starts_with("for ") || clause.starts_with("during "))
            && clause
                .rsplit(' ')
                .next()
                .is_some_and(|w| SCOPES.contains(&w))
    })
}

fn task_ref(tok: &str) -> bool {
    let tok = tok.trim_end_matches(['.', ':', '!', '?']);
    if let Some((pre, num)) = tok.rsplit_once('#') {
        return num.len() >= 2
            && num.bytes().all(|b| b.is_ascii_digit())
            && pre
                .bytes()
                .all(|b| b.is_ascii_alphanumeric() || b == b'-' || b == b'/');
    }
    if let Some((pre, num)) = tok.split_once('-') {
        return (2..=5).contains(&pre.len())
            && pre.bytes().all(|b| b.is_ascii_uppercase())
            && !NON_TICKET.contains(&pre)
            && num.len() >= 2
            && num.bytes().all(|b| b.is_ascii_digit());
    }
    tok.split_once("_test_")
        .is_some_and(|(_, n)| !n.is_empty() && n.bytes().all(|b| b.is_ascii_digit()))
}

#[cfg(test)]
mod tests {
    use super::is_task_brief;

    #[test]
    fn flags_role_assignments_and_single_task_orders() {
        assert!(is_task_brief("You are the reviewer of the pinned diff."));
        assert!(is_task_brief(
            "For Orbit repository tasks, do not modify files."
        ));
        assert!(is_task_brief("Builder for ORB-412: commit on the branch."));
        assert!(is_task_brief("Follow up on orbit#412 first."));
        assert!(is_task_brief("Use only orbit_test_412 databases."));
        assert!(is_task_brief(
            "Work only inside /tmp/agents/wt/orbit-12 and never touch main."
        ));
        assert!(is_task_brief(
            "Do not change behavior beyond the card; log follow-ups as ticket comments."
        ));
    }

    #[test]
    fn keeps_standing_rules() {
        assert!(!is_task_brief("Always use yarn; never npm."));
        assert!(!is_task_brief("Strings are UTF-8 and hashes are SHA-256."));
        assert!(!is_task_brief(
            "For Rust projects, run clippy with -D warnings."
        ));
        assert!(!is_task_brief("Lead with the answer, then the detail."));
        assert!(!is_task_brief(
            "Never write scratch files under /tmp/; use the workspace scratch directory."
        ));
        assert!(!is_task_brief("Keep shadows subtle on the card component."));
        assert!(!is_task_brief(
            "Encrypt secrets at rest with AES-256 and sign releases with RSA-4096."
        ));
        assert!(!is_task_brief(
            "Use ECDSA-256, ES-2022, PEP-8, HTTP-2, SQL-92, CSS-3, JSX-2020, and TSX-18."
        ));
    }
}
