pub use memory_service::doctor::CommandResult;

pub fn ok(out: Vec<String>) -> CommandResult {
    CommandResult::ok(out)
}

pub fn fail(err: Vec<String>) -> CommandResult {
    CommandResult::fail(err)
}

pub fn lines(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}

pub fn with_usage(head: Vec<String>, usage: &[&str]) -> Vec<String> {
    let mut v = head;
    v.extend(usage.iter().map(|s| (*s).to_owned()));
    v
}
