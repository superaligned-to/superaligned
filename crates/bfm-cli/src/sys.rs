use bfm_core::compat::{Env, process_env};

#[derive(Clone, Debug)]
pub struct Sys {
    pub home: String,
    pub cwd: String,
    pub env: Env,
}

impl Sys {
    pub fn process() -> Self {
        let env = process_env();
        let home = ["HOME", "USERPROFILE"]
            .iter()
            .find_map(|k| std::env::var(k).ok().filter(|h| !h.is_empty()))
            .unwrap_or_else(|| "/".to_owned());
        let cwd = std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| ".".to_owned());
        Self { home, cwd, env }
    }
}

pub fn hostname() -> String {
    std::process::Command::new("hostname")
        .output()
        .ok()
        .filter(|o| o.status.success())
        .map(|o| String::from_utf8_lossy(&o.stdout).trim().to_owned())
        .filter(|h| !h.is_empty())
        .unwrap_or_else(|| "localhost".to_owned())
}

pub fn is_tty() -> bool {
    use std::io::IsTerminal as _;
    std::io::stdin().is_terminal() && std::io::stdout().is_terminal()
}

pub fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_millis() as f64)
}

pub fn iso_time(ms: f64) -> String {
    chrono::DateTime::from_timestamp_millis(ms as i64)
        .map(|d| d.format("%Y-%m-%dT%H:%M:%S%.3fZ").to_string())
        .unwrap_or_default()
}
