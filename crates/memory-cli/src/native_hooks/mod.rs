mod cursor;
mod host;
mod input;

use std::path::Path;
use std::time::Duration;

use tokio::io::{AsyncRead, AsyncReadExt};

use crate::result::CommandResult;
use crate::sys::Sys;

const MAX_INPUT_BYTES: usize = 1_048_576;
const USAGE: &str = "usage: memory hook <harness> <event> [--settings-file <absolute path>] [--timeout-ms <1..30000>]";

struct Options<'a> {
    harness: &'a str,
    event: &'a str,
    settings_file: Option<&'a str>,
    timeout_ms: u64,
}

fn valid_event(harness: &str, event: &str) -> bool {
    match harness {
        "omp" | "amp" | "cline-cli" | "opencode" => {
            matches!(event, "prompt" | "tool" | "session-end")
        }
        "claude-code" => matches!(event, "UserPromptSubmit" | "PostToolUse" | "SessionEnd"),
        "codex" => matches!(event, "UserPromptSubmit" | "PostToolUse"),
        "cursor" => matches!(
            event,
            "sessionStart"
                | "beforeSubmitPrompt"
                | "postToolUse"
                | "postToolUseFailure"
                | "sessionEnd"
        ),
        "gemini-cli" => matches!(event, "BeforeAgent" | "AfterTool" | "SessionEnd"),
        "copilot-cli" => matches!(
            event,
            "userPromptTransformed" | "postToolUse" | "postToolUseFailure" | "sessionEnd"
        ),
        "kiro-cli" => matches!(event, "UserPromptSubmit" | "SessionEnd"),
        "devin-cli" => matches!(event, "UserPromptSubmit" | "PostToolUse" | "SessionEnd"),
        _ => false,
    }
}

impl<'a> Options<'a> {
    fn parse(argv: &'a [String]) -> Result<Self, &'static str> {
        let (Some(harness), Some(event)) = (argv.first(), argv.get(1)) else {
            return Err(USAGE);
        };
        if !valid_event(harness, event) {
            return Err("memory: unsupported native hook harness or event");
        }
        let mut opts = Self {
            harness,
            event,
            settings_file: None,
            timeout_ms: 8000,
        };
        let mut rest = argv[2..].iter();
        let mut timeout_seen = false;
        while let Some(flag) = rest.next() {
            match flag.as_str() {
                "--settings-file" if opts.settings_file.is_none() => {
                    let path = rest.next().ok_or(USAGE)?;
                    if !Path::new(path).is_absolute() {
                        return Err("memory: --settings-file must be absolute");
                    }
                    opts.settings_file = Some(path);
                }
                "--timeout-ms" if !timeout_seen => {
                    timeout_seen = true;
                    opts.timeout_ms = rest
                        .next()
                        .and_then(|v| v.parse().ok())
                        .filter(|n| (1..=30000).contains(n))
                        .ok_or(USAGE)?;
                }
                _ => return Err(USAGE),
            }
        }
        Ok(opts)
    }
}

async fn read_input<R: AsyncRead + Unpin>(reader: &mut R) -> Result<Vec<u8>, &'static str> {
    let mut bytes = Vec::with_capacity(4096);
    reader
        .take((MAX_INPUT_BYTES + 1) as u64)
        .read_to_end(&mut bytes)
        .await
        .map_err(|_| "stdin_unavailable")?;
    if bytes.len() > MAX_INPUT_BYTES {
        return Err("stdin_limit");
    }
    Ok(bytes)
}

fn fail_open(output: String, reason: &'static str) -> CommandResult {
    CommandResult {
        exit_code: 0,
        out: if output.is_empty() {
            Vec::new()
        } else {
            vec![output]
        },
        err: vec![format!("memory hook: {reason}; continuing without memory")],
        linger: false,
    }
}

pub(crate) async fn run<R: AsyncRead + Unpin>(
    argv: &[String],
    sys: &Sys,
    mut stdin: R,
) -> CommandResult {
    if argv.iter().any(|a| a == "--help" || a == "-h") {
        return CommandResult::ok(vec![USAGE.to_owned()]);
    }
    let opts = match Options::parse(argv) {
        Ok(opts) => opts,
        Err(message) => return CommandResult::fail(vec![message.to_owned(), USAGE.to_owned()]),
    };
    let deadline = tokio::time::Instant::now() + Duration::from_millis(opts.timeout_ms);
    let bytes = match tokio::time::timeout_at(deadline, read_input(&mut stdin)).await {
        Ok(Ok(bytes)) => bytes,
        Ok(Err(reason)) => return fail_open(input::empty(opts.harness, opts.event), reason),
        Err(_) => return fail_open(input::empty(opts.harness, opts.event), "stdin_deadline"),
    };
    if opts.harness == "claude-code" && cursor::superseded(opts.event, &bytes, &sys.home) {
        let output = input::empty(opts.harness, opts.event);

        return CommandResult::ok(if output.is_empty() {
            Vec::new()
        } else {
            vec![output]
        });
    }
    let mut action = match input::parse(opts.harness, opts.event, &bytes) {
        Ok(action) => action,
        Err(_) => {
            return fail_open(
                input::empty(opts.harness, opts.event),
                "invalid_native_input",
            );
        }
    };
    drop(bytes);
    match host::execute(opts.harness, opts.settings_file, &mut action, sys, deadline).await {
        Ok(context) => {
            let output = input::render(&action.output, context.as_deref());
            CommandResult::ok(if output.is_empty() {
                Vec::new()
            } else {
                vec![output]
            })
        }
        Err(reason) => fail_open(input::render(&action.output, None), reason),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn args(values: &[&str]) -> Vec<String> {
        values.iter().map(|s| (*s).to_owned()).collect()
    }

    #[tokio::test]
    async fn missing_client_settings_fail_open_without_server_config_or_prompt_leaks() {
        let sys = Sys {
            home: format!("/tmp/memory-native-absent-{}", uuid::Uuid::new_v4()),
            cwd: "/tmp".to_owned(),
            env: Default::default(),
        };
        let payload = br#"{"session_id":"s","prompt":"private prompt sentinel"}"#;
        let result = run(&args(&["omp", "prompt"]), &sys, payload.as_slice()).await;
        assert_eq!(result.exit_code, 0);
        assert_eq!(result.out, vec!["{\"context\":\"\"}"]);
        assert_eq!(result.err.len(), 1);
        assert!(!result.err[0].contains("private prompt"));
        assert!(!result.err[0].contains(&sys.home));
    }

    #[tokio::test]
    async fn invalid_input_returns_host_empty_response_without_payload_diagnostics() {
        let sys = Sys {
            home: "/tmp".to_owned(),
            cwd: "/tmp".to_owned(),
            env: Default::default(),
        };
        let result = run(
            &args(&["cursor", "beforeSubmitPrompt"]),
            &sys,
            b"private invalid input".as_slice(),
        )
        .await;
        assert_eq!(result.exit_code, 0);
        assert_eq!(result.out, vec!["{\"continue\":true}"]);
        assert_eq!(result.err.len(), 1);
        assert!(!result.err[0].contains("private invalid"));
    }

    #[test]
    fn command_rejects_unknown_targets_events_and_options() {
        for argv in [
            args(&["unknown", "prompt"]),
            args(&["omp", "agent_end"]),
            args(&["cursor", "prompt"]),
            args(&["kiro-cli", "PostToolUse"]),
            args(&["omp", "prompt", "--config", "/tmp/config"]),
            args(&["omp", "prompt", "--settings-file", "relative.json"]),
            args(&["omp", "prompt", "--timeout-ms", "0"]),
            args(&["omp", "prompt", "--timeout-ms", "30001"]),
        ] {
            assert!(Options::parse(&argv).is_err(), "{argv:?}");
        }
    }

    #[test]
    fn command_accepts_selected_settings_and_host_deadline() {
        let argv = args(&[
            "omp",
            "session-end",
            "--settings-file",
            "/tmp/profile.json",
            "--timeout-ms",
            "1400",
        ]);
        let opts = Options::parse(&argv).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(opts.harness, "omp");
        assert_eq!(opts.event, "session-end");
        assert_eq!(opts.settings_file, Some("/tmp/profile.json"));
        assert_eq!(opts.timeout_ms, 1400);
    }

    #[tokio::test]
    async fn stdin_rejects_oversized_input_without_reading_the_rest() {
        let bytes = vec![b'x'; MAX_INPUT_BYTES + 100];
        let mut reader = bytes.as_slice();
        assert!(read_input(&mut reader).await.is_err());
        assert_eq!(reader.len(), 99);
    }

    #[tokio::test]
    async fn stdin_keeps_exact_json_bytes() {
        let bytes = b" {\"session_id\":\"s\",\"prompt\":\"hello\"}\n";
        assert_eq!(
            read_input(&mut bytes.as_slice()).await.ok().as_deref(),
            Some(bytes.as_slice())
        );
    }
}
