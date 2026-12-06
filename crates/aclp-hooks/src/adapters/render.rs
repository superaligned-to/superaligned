use serde_json::json;

use crate::types::{HookOutput, Outcome};

pub const LIVE_LOOP_GUIDANCE: &str = "Use Superaligned MCP tools (`recall_run`, `graph_search_lexical`, `graph_traverse`) for deeper context and `graph_apply` to record durable decisions, preferences, facts, or corrections as you work.";

fn format_memory_item(item: &str) -> String {
    if item.starts_with("- ") || item.starts_with("* ") {
        item.to_owned()
    } else {
        format!("- {item}")
    }
}

#[must_use]
pub fn format_context(outcome: &Outcome) -> String {
    let mut blocks: Vec<String> = Vec::new();
    let mut bare_lines: Vec<String> = Vec::new();
    let mut bare_insert_at: Option<usize> = None;

    for raw in &outcome.context {
        let item = raw.trim();
        if item.is_empty() {
            continue;
        }
        if item.starts_with("<superaligned-memory") {
            blocks.push(item.to_owned());
        } else {
            if bare_insert_at.is_none() {
                bare_insert_at = Some(blocks.len());
            }
            bare_lines.push(format_memory_item(item));
        }
    }

    if !bare_lines.is_empty() {
        let wrapped = format!(
            "<superaligned-memory>\n{}\n\n{LIVE_LOOP_GUIDANCE}\n</superaligned-memory>",
            bare_lines.join("\n")
        );
        if let Some(pos) = bare_insert_at {
            blocks.insert(pos, wrapped);
        }
    }

    blocks.join("\n\n")
}

#[must_use]
pub fn joined(outcome: &Outcome) -> String {
    format_context(outcome)
}

#[must_use]
pub const fn quiet() -> HookOutput {
    HookOutput::ok()
}

#[must_use]
pub fn fail_open(outcome: &Outcome) -> HookOutput {
    match &outcome.blocked {
        None => HookOutput::ok(),
        Some(reason) => HookOutput::stderr(
            format!("ACLP could not add context to this prompt: {reason}\n"),
            0,
        ),
    }
}

#[must_use]
pub fn context_hook(
    event: &str,
    prompt_event: &str,
    hook_event_name: &str,
    tool_event: Option<&str>,
    outcome: &Outcome,
) -> HookOutput {
    if tool_event == Some(event) {
        if let Some(reason) = &outcome.blocked {
            return HookOutput::stderr(format!("ACLP blocked this tool: {reason}\n"), 2);
        }
        return HookOutput::ok();
    }
    if event != prompt_event {
        return HookOutput::ok();
    }
    if let Some(reason) = &outcome.blocked {
        return HookOutput::stderr(format!("ACLP blocked this prompt: {reason}\n"), 2);
    }
    let context = joined(outcome);
    if context.is_empty() {
        return HookOutput::ok();
    }
    let body = json!({
        "hookSpecificOutput": {
            "hookEventName": hook_event_name,
            "additionalContext": context,
        }
    });
    HookOutput::stdout(format!("{body}\n"))
}

#[must_use]
pub fn plugin_render(
    event: &str,
    prompt_event: &str,
    tool_event: &str,
    outcome: &Outcome,
) -> HookOutput {
    if event == tool_event {
        if let Some(reason) = &outcome.blocked {
            let body = json!({ "blocked": reason });
            return HookOutput::stdout(format!("{body}\n"));
        }
        return HookOutput::ok();
    }
    if event != prompt_event {
        return HookOutput::ok();
    }
    if let Some(reason) = &outcome.blocked {
        let body = json!({ "blocked": reason });
        return HookOutput::stdout(format!("{body}\n"));
    }
    let context = joined(outcome);
    if context.is_empty() {
        return HookOutput::ok();
    }
    let body = json!({ "context": context });
    HookOutput::stdout(format!("{body}\n"))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn format_context_frames_bare_items_with_live_loop_guidance_and_handles_edge_cases() {
        assert_eq!(format_context(&Outcome::default()), "");
        assert_eq!(
            format_context(&Outcome {
                context: vec!["".to_owned(), "   \n\t  ".to_owned()],
                blocked: None,
                failed: None,
            }),
            ""
        );

        let single = format_context(&Outcome {
            context: vec!["  Use Postgres 18.  ".to_owned()],
            blocked: None,
            failed: None,
        });
        assert_eq!(
            single,
            format!(
                "<superaligned-memory>\n- Use Postgres 18.\n\n{LIVE_LOOP_GUIDANCE}\n</superaligned-memory>"
            )
        );

        let multi = format_context(&Outcome {
            context: vec![
                "  ".to_owned(),
                "First fact.".to_owned(),
                "- Already hyphen bulleted.".to_owned(),
                "* Already star bulleted.".to_owned(),
            ],
            blocked: None,
            failed: None,
        });
        assert_eq!(
            multi,
            format!(
                "<superaligned-memory>\n- First fact.\n- Already hyphen bulleted.\n* Already star bulleted.\n\n{LIVE_LOOP_GUIDANCE}\n</superaligned-memory>"
            )
        );

        let preframed =
            "<superaligned-memory graph=\"work\">\n- Existing block.\n</superaligned-memory>";
        assert_eq!(
            format_context(&Outcome {
                context: vec![format!("  {preframed}  ")],
                blocked: None,
                failed: None,
            }),
            preframed
        );

        let mixed = format_context(&Outcome {
            context: vec![preframed.to_owned(), "Bare follow-up.".to_owned()],
            blocked: None,
            failed: None,
        });
        assert_eq!(
            mixed,
            format!(
                "{preframed}\n\n<superaligned-memory>\n- Bare follow-up.\n\n{LIVE_LOOP_GUIDANCE}\n</superaligned-memory>"
            )
        );
    }

    #[test]
    fn context_hook_and_plugin_render_return_ok_for_whitespace_only_context() {
        let whitespace = Outcome {
            context: vec!["   ".to_owned(), "\n".to_owned()],
            blocked: None,
            failed: None,
        };
        assert_eq!(
            context_hook(
                "UserPromptSubmit",
                "UserPromptSubmit",
                "UserPromptSubmit",
                Some("PreToolUse"),
                &whitespace,
            ),
            HookOutput::ok()
        );
        assert_eq!(
            plugin_render("prompt", "prompt", "tool.before", &whitespace),
            HookOutput::ok()
        );
    }
}
