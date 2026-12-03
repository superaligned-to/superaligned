use serde_json::json;

use crate::types::{HookOutput, Outcome};

#[must_use]
pub fn joined(outcome: &Outcome) -> String {
    outcome.context.join("\n\n")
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
    if outcome.context.is_empty() {
        return HookOutput::ok();
    }
    let body = json!({
        "hookSpecificOutput": {
            "hookEventName": hook_event_name,
            "additionalContext": joined(outcome),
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
    if outcome.context.is_empty() {
        return HookOutput::ok();
    }
    let body = json!({ "context": joined(outcome) });
    HookOutput::stdout(format!("{body}\n"))
}
