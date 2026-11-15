use std::path::Path;

use serde::{Deserialize, Serialize};
use url::{Host, Url};

pub const DEFAULT_API: &str = "http://127.0.0.1:8787";
pub const DEFAULT_SHORTCUT: &str = "CmdOrCtrl+Shift+M";
pub const TEMPLATE: &str = "# memory desktop settings. Restart the app after editing.\n\
\n\
# The memory API the app talks to. Loopback only.\n\
api = \"http://127.0.0.1:8787\"\n\
\n\
# Load this dashboard instead of the built-in one. Empty uses the built-in dashboard.\n\
dashboard = \"\"\n\
\n\
# Optional namespace for quick recall. Empty uses the daemon default.\n\
namespace = \"\"\n\
\n\
# Start the BFM daemon on launch when it is not running.\n\
start_daemon = false\n\
\n\
# Global shortcut for quick recall.\n\
shortcut = \"CmdOrCtrl+Shift+M\"\n\
\n\
# Show the Dock icon. By default the app lives in the menu bar only.\n\
show_dock = true\n\
\n\
# Seconds between health checks.\n\
poll_secs = 5\n\
\n\
# Path to the bfm binary. Empty searches ~/.local/bin and PATH for bfm, then memory.\n\
bfm_bin = \"\"\n";

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default, deny_unknown_fields)]
pub struct Config {
    pub api: String,
    pub dashboard: String,
    pub namespace: String,
    pub start_daemon: bool,
    pub shortcut: String,
    pub show_dock: bool,
    pub poll_secs: u64,
    pub bfm_bin: String,
}

impl Default for Config {
    fn default() -> Self {
        Self {
            api: DEFAULT_API.to_owned(),
            dashboard: String::new(),
            namespace: String::new(),
            start_daemon: false,
            shortcut: DEFAULT_SHORTCUT.to_owned(),
            show_dock: true,
            poll_secs: 5,
            bfm_bin: String::new(),
        }
    }
}

fn loopback(raw: &str, key: &str) -> Result<(), String> {
    let url = Url::parse(raw).map_err(|e| format!("{key} is not a URL: {e}"))?;

    if !matches!(url.scheme(), "http" | "https") {
        return Err(format!("{key} must be http or https"));
    }

    let ok = match url.host() {
        Some(Host::Domain(d)) => d.eq_ignore_ascii_case("localhost"),
        Some(Host::Ipv4(a)) => a.is_loopback(),
        Some(Host::Ipv6(a)) => a.is_loopback(),
        None => false,
    };

    if ok {
        Ok(())
    } else {
        Err(format!(
            "{key} must point at this machine (127.0.0.1, ::1 or localhost)"
        ))
    }
}

pub fn validate(cfg: &Config) -> Result<(), String> {
    loopback(&cfg.api, "api")?;

    if !cfg.dashboard.is_empty() {
        loopback(&cfg.dashboard, "dashboard")?;
    }

    if cfg.shortcut.trim().is_empty() {
        return Err("shortcut must not be empty".to_owned());
    }

    if !(2..=300).contains(&cfg.poll_secs) {
        return Err("poll_secs must be between 2 and 300".to_owned());
    }

    Ok(())
}

pub fn parse(text: &str) -> Result<Config, String> {
    let cfg: Config = toml::from_str(text).map_err(|e| e.to_string())?;

    validate(&cfg)?;

    Ok(cfg)
}

pub fn load(path: &Path) -> Result<Config, String> {
    match std::fs::read_to_string(path) {
        Ok(text) => parse(&text),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Config::default()),
        Err(e) => Err(format!("{}: {e}", path.display())),
    }
}

pub const LEGACY_ID: &str = "to.superaligned.memory";

pub fn load_or_legacy(path: &Path) -> Result<Config, String> {
    if path.exists() {
        return load(path);
    }

    let legacy = path
        .parent()
        .and_then(Path::parent)
        .zip(path.file_name())
        .map(|(root, name)| root.join(LEGACY_ID).join(name));

    match legacy {
        Some(p) if p.exists() => load(&p),
        _ => load(path),
    }
}

pub fn api_base(cfg: &Config) -> String {
    cfg.api.trim_end_matches('/').to_owned()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_empty_file_is_the_defaults() {
        assert_eq!(parse("").ok(), Some(Config::default()));
    }

    #[test]
    fn bfm_bin_parses_and_the_old_key_is_refused() {
        assert_eq!(
            parse("bfm_bin = \"/opt/bfm\"\n").map(|c| c.bfm_bin).ok(),
            Some("/opt/bfm".to_owned())
        );
        let old = format!("{}_bin = \"/opt/bfm\"\n", "memory");
        assert!(parse(&old).is_err());
    }

    #[test]
    fn the_template_parses_to_the_defaults() {
        assert_eq!(parse(TEMPLATE).ok(), Some(Config::default()));
    }

    #[test]
    fn the_earlier_identifier_folder_is_read_until_the_upgrade_moves_it() {
        let root = std::env::temp_dir().join(format!("bfm-desktop-{}", std::process::id()));
        let old = root.join(LEGACY_ID);
        let new = root.join("to.superaligned.bfm");

        std::fs::create_dir_all(&old).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(old.join("desktop.toml"), "poll_secs = 9\n")
            .unwrap_or_else(|e| panic!("{e}"));

        let read = load_or_legacy(&new.join("desktop.toml")).unwrap_or_default();

        assert_eq!(read.poll_secs, 9);

        std::fs::create_dir_all(&new).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(new.join("desktop.toml"), "poll_secs = 7\n")
            .unwrap_or_else(|e| panic!("{e}"));

        assert_eq!(
            load_or_legacy(&new.join("desktop.toml"))
                .unwrap_or_default()
                .poll_secs,
            7
        );

        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn a_missing_file_is_the_defaults() {
        let path = std::env::temp_dir().join("bfm-desktop-no-such-config.toml");

        assert_eq!(load(&path).ok(), Some(Config::default()));
    }

    #[test]
    fn a_remote_api_is_refused() {
        let err = parse("api = \"https://memory.example.com\"")
            .err()
            .unwrap_or_default();

        assert!(err.contains("this machine"), "{err}");
    }

    #[test]
    fn loopback_spellings_pass() {
        for url in [
            "http://127.0.0.1:8787",
            "http://localhost:9",
            "http://[::1]:8787",
        ] {
            assert!(loopback(url, "api").is_ok(), "{url}");
        }
    }

    #[test]
    fn a_non_http_scheme_is_refused() {
        assert!(parse("api = \"file:///etc/passwd\"").is_err());
    }

    #[test]
    fn unknown_keys_are_refused() {
        assert!(parse("typo = 1").is_err());
    }

    #[test]
    fn the_poll_interval_is_bounded() {
        assert!(parse("poll_secs = 1").is_err());
        assert!(parse("poll_secs = 301").is_err());
        assert!(parse("poll_secs = 30").is_ok());
    }

    #[test]
    fn a_custom_dashboard_must_be_loopback_too() {
        assert!(parse("dashboard = \"http://example.com\"").is_err());
        assert!(parse("dashboard = \"http://127.0.0.1:8790\"").is_ok());
    }
}
