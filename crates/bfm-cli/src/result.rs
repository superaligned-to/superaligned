pub use bfm_engine::service::doctor::CommandResult;

pub fn ok(out: Vec<String>) -> CommandResult {
    CommandResult::ok(out)
}

pub fn fail(err: Vec<String>) -> CommandResult {
    CommandResult::fail(err)
}

pub fn lines(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}
