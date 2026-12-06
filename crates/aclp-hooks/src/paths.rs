use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Platform {
    MacOs,
    Linux,
    Windows,
    Other,
}

impl Platform {
    #[must_use]
    pub const fn current() -> Self {
        if cfg!(target_os = "macos") {
            Self::MacOs
        } else if cfg!(target_os = "windows") {
            Self::Windows
        } else if cfg!(target_os = "linux") {
            Self::Linux
        } else {
            Self::Other
        }
    }
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct HookEnv {
    pub home: PathBuf,
    pub cwd: PathBuf,
    pub platform: Platform,
    pub vars: BTreeMap<String, String>,
}

impl HookEnv {
    #[must_use]
    pub fn current() -> Self {
        let platform = Platform::current();
        let vars: BTreeMap<String, String> = std::env::vars()
            .map(|(k, v)| {
                if platform == Platform::Windows {
                    (k.to_ascii_uppercase(), v)
                } else {
                    (k, v)
                }
            })
            .collect();
        let home = home_from_vars(&vars, platform);
        let cwd = std::env::current_dir().unwrap_or_else(|_| PathBuf::from("."));
        Self {
            home,
            cwd,
            platform,
            vars,
        }
    }

    #[must_use]
    pub fn with_paths(home: impl Into<PathBuf>, cwd: impl Into<PathBuf>) -> Self {
        Self {
            home: home.into(),
            cwd: cwd.into(),
            platform: Platform::current(),
            vars: BTreeMap::new(),
        }
    }

    #[must_use]
    pub fn with_var(mut self, key: impl Into<String>, value: impl Into<String>) -> Self {
        self.vars.insert(key.into(), value.into());
        self
    }

    #[must_use]
    pub fn with_platform(mut self, platform: Platform) -> Self {
        self.platform = platform;
        self
    }

    #[must_use]
    pub fn var(&self, name: &str) -> Option<&str> {
        lookup_var(&self.vars, name, self.platform)
    }

    #[must_use]
    pub fn resolve_env_path(&self, name: &str) -> Option<PathBuf> {
        let raw = self.var(name)?;
        Some(self.resolve_path(raw))
    }

    #[must_use]
    pub fn resolve_path(&self, raw: &str) -> PathBuf {
        let path = Path::new(raw);
        if is_absolute_for(path, raw, self.platform) {
            path.to_path_buf()
        } else {
            self.cwd.join(path)
        }
    }

    #[must_use]
    pub fn resolve_from_home(&self, raw: &str) -> PathBuf {
        let path = Path::new(raw);
        if is_absolute_for(path, raw, self.platform) {
            path.to_path_buf()
        } else {
            self.home.join(path)
        }
    }

    #[must_use]
    pub fn env_path(&self, name: &str, fallback: PathBuf) -> PathBuf {
        self.resolve_env_path(name).unwrap_or(fallback)
    }

    #[must_use]
    pub fn xdg_config_dir(&self) -> PathBuf {
        self.resolve_env_path("XDG_CONFIG_HOME")
            .unwrap_or_else(|| self.home.join(".config"))
    }

    #[must_use]
    pub fn appdata_dir(&self) -> PathBuf {
        self.resolve_env_path("APPDATA")
            .unwrap_or_else(|| self.home.join("AppData").join("Roaming"))
    }

    #[must_use]
    pub fn config_dir(&self) -> PathBuf {
        self.resolve_env_path("ACLP_CONFIG_DIR")
            .unwrap_or_else(|| self.xdg_config_dir().join("aclp"))
    }

    #[must_use]
    pub fn hook_binary_path(&self) -> PathBuf {
        let name = if self.platform == Platform::Windows {
            "aclp-hook.exe"
        } else {
            "aclp-hook"
        };
        self.config_dir().join("bin").join(name)
    }

    #[must_use]
    pub fn registry_path(&self) -> PathBuf {
        self.config_dir().join("servers.json")
    }

    #[must_use]
    pub fn health_path(&self) -> PathBuf {
        self.config_dir().join("health.json")
    }

    #[must_use]
    pub fn hook_log_path(&self) -> PathBuf {
        self.config_dir().join("hook.log")
    }

    #[must_use]
    pub fn credentials_path(&self) -> PathBuf {
        self.config_dir().join("credentials.json")
    }
}

#[must_use]
pub fn is_absolute_for(path: &Path, raw: &str, platform: Platform) -> bool {
    if path.is_absolute() {
        return true;
    }
    if platform == Platform::Windows {
        let bytes = raw.as_bytes();
        let drive = bytes.len() >= 3
            && bytes[0].is_ascii_alphabetic()
            && bytes[1] == b':'
            && (bytes[2] == b'\\' || bytes[2] == b'/');
        let unc = raw.starts_with(r"\\");
        return drive || unc;
    }
    false
}

fn lookup_var<'a>(
    vars: &'a BTreeMap<String, String>,
    name: &str,
    platform: Platform,
) -> Option<&'a str> {
    if let Some(val) = vars
        .get(name)
        .map(String::as_str)
        .filter(|v| !v.trim().is_empty())
    {
        return Some(val);
    }
    if platform == Platform::Windows {
        return vars
            .iter()
            .find(|(k, _)| k.eq_ignore_ascii_case(name))
            .map(|(_, v)| v.as_str())
            .filter(|v| !v.trim().is_empty());
    }
    None
}

fn home_from_vars(vars: &BTreeMap<String, String>, platform: Platform) -> PathBuf {
    let non_empty = |k: &str| lookup_var(vars, k, platform);
    if platform == Platform::Windows {
        if let Some(profile) = non_empty("USERPROFILE") {
            return PathBuf::from(profile);
        }
        if let (Some(drive), Some(path)) = (non_empty("HOMEDRIVE"), non_empty("HOMEPATH")) {
            return PathBuf::from(format!("{drive}{path}"));
        }
    }
    if let Some(home) = non_empty("HOME") {
        return PathBuf::from(home);
    }
    if let Some(profile) = non_empty("USERPROFILE") {
        return PathBuf::from(profile);
    }
    PathBuf::from(".")
}

#[must_use]
pub fn config_dir(env: &HookEnv) -> PathBuf {
    env.config_dir()
}

#[must_use]
pub fn xdg_config_dir(env: &HookEnv) -> PathBuf {
    env.xdg_config_dir()
}

#[must_use]
pub fn appdata_dir(env: &HookEnv) -> PathBuf {
    env.appdata_dir()
}

#[must_use]
pub fn hook_binary_path(env: &HookEnv) -> PathBuf {
    env.hook_binary_path()
}

#[must_use]
pub fn registry_path(env: &HookEnv) -> PathBuf {
    env.registry_path()
}

#[must_use]
pub fn health_path(env: &HookEnv) -> PathBuf {
    env.health_path()
}

#[must_use]
pub fn hook_log_path(env: &HookEnv) -> PathBuf {
    env.hook_log_path()
}

#[must_use]
pub fn credentials_path(env: &HookEnv) -> PathBuf {
    env.credentials_path()
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn windows_env_lookup_is_case_insensitive() {
        let env = HookEnv::with_paths("C:\\Users\\dev", "C:\\work")
            .with_platform(Platform::Windows)
            .with_var("AppData", "C:\\Users\\dev\\AppData\\Roaming")
            .with_var("xdg_config_home", "C:\\Users\\dev\\.config");
        assert_eq!(env.var("APPDATA"), Some("C:\\Users\\dev\\AppData\\Roaming"));
        assert_eq!(env.var("XDG_CONFIG_HOME"), Some("C:\\Users\\dev\\.config"));
        assert_eq!(
            env.appdata_dir(),
            PathBuf::from("C:\\Users\\dev\\AppData\\Roaming")
        );

        let unix = HookEnv::with_paths("/home/dev", "/work")
            .with_platform(Platform::Linux)
            .with_var("xdg_config_home", "/tmp/xdg");
        assert_eq!(unix.var("XDG_CONFIG_HOME"), None);
    }
}
