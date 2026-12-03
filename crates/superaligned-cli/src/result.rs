#[derive(Debug, Clone, PartialEq, Eq)]
pub struct CommandResult {
    pub exit_code: u32,
    pub out: Vec<String>,
    pub err: Vec<String>,
}

impl CommandResult {
    #[must_use]
    pub fn ok(out: Vec<String>) -> Self {
        Self {
            exit_code: 0,
            out,
            err: Vec::new(),
        }
    }

    #[must_use]
    pub fn fail(err: Vec<String>) -> Self {
        Self {
            exit_code: 1,
            out: Vec::new(),
            err,
        }
    }
}

pub fn ok(out: Vec<String>) -> CommandResult {
    CommandResult::ok(out)
}

pub fn fail(err: Vec<String>) -> CommandResult {
    CommandResult::fail(err)
}
