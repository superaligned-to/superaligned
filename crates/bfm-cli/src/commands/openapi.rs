use crate::args::{last_of, parse_long};
use crate::result::CommandResult;

pub const OPENAPI_USAGE: &str = "usage: bfm openapi [--write <path>]";

pub fn run_openapi(rest: &[String]) -> CommandResult {
    let parsed = match parse_long(rest, &["--write"], &[]) {
        Ok(p) => p,
        Err(e) => return CommandResult::fail(vec![e, OPENAPI_USAGE.to_owned()]),
    };
    let text = match bfm_server::openapi::render() {
        Ok(t) => t,
        Err(e) => return CommandResult::fail(vec![e]),
    };
    match last_of(&parsed, "--write") {
        Some(path) => match std::fs::write(path, &text) {
            Ok(()) => CommandResult::ok(vec![format!("wrote {path}")]),
            Err(e) => CommandResult::fail(vec![format!("cannot write {path}: {e}")]),
        },
        None => CommandResult::ok(vec![text.trim_end().to_owned()]),
    }
}
