use memory_service::env_compat::Env;

#[derive(Clone, Debug)]
pub struct Io {
    pub is_tty: bool,
    pub env: Env,
}

pub fn current_io() -> Io {
    Io {
        is_tty: crate::sys::is_tty(),
        env: memory_service::env_compat::process_env(),
    }
}

pub fn can_prompt(io: &Io) -> bool {
    if io.env.contains_key("MEMORY_NO_PROMPT") {
        return false;
    }
    if let Some(ci) = io.env.get("CI")
        && ci != "false"
    {
        return false;
    }
    io.is_tty
}

#[derive(Debug)]
pub struct PromptCancelled;

pub fn missing_flags(what: &str, flags: &[&str]) -> Vec<String> {
    vec![
        format!("{what} needs a terminal to ask questions, and there is not one here."),
        format!("Pass the values instead: {}", flags.join(" ")),
    ]
}

pub fn cancelled<T>(res: Result<T, inquire::InquireError>) -> Result<T, PromptCancelled> {
    match res {
        Ok(v) => Ok(v),
        Err(_) => {
            println!("Cancelled. Nothing was written.");
            Err(PromptCancelled)
        }
    }
}
