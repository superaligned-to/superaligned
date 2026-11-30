#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandResult {
    pub exit_code: u32,
    pub out: Vec<String>,
    pub err: Vec<String>,
    pub linger: bool,
}

impl CommandResult {
    #[must_use]
    pub fn ok(out: Vec<String>) -> Self {
        Self {
            exit_code: 0,
            out,
            err: Vec::new(),
            linger: false,
        }
    }

    #[must_use]
    pub fn fail(err: Vec<String>) -> Self {
        Self {
            exit_code: 1,
            out: Vec::new(),
            err,
            linger: false,
        }
    }
}

pub fn ok(out: Vec<String>) -> CommandResult {
    CommandResult::ok(out)
}

pub fn fail(err: Vec<String>) -> CommandResult {
    CommandResult::fail(err)
}

pub fn lines(items: &[&str]) -> Vec<String> {
    items.iter().map(|s| (*s).to_owned()).collect()
}
