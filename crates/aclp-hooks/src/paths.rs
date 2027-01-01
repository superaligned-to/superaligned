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
        return vars.iter().find_map(|(k, v)| {
            (k.eq_ignore_ascii_case(name) && !v.trim().is_empty()).then_some(v.as_str())
        });
    }
    None
}

fn home_dir_with<F>(platform: Platform, lookup: F) -> Option<PathBuf>
where
    F: Fn(&str) -> Option<String>,
{
    let non_empty = |k: &str| lookup(k).filter(|v| !v.trim().is_empty());
    if platform == Platform::Windows {
        if let Some(profile) = non_empty("USERPROFILE") {
            return Some(PathBuf::from(profile));
        }
        if let (Some(drive), Some(path)) = (non_empty("HOMEDRIVE"), non_empty("HOMEPATH")) {
            return Some(PathBuf::from(format!("{drive}{path}")));
        }
        return non_empty("HOME").map(PathBuf::from);
    }
    if let Some(home) = non_empty("HOME") {
        return Some(PathBuf::from(home));
    }
    non_empty("USERPROFILE").map(PathBuf::from)
}

#[must_use]
pub fn home_dir_from_vars(vars: &BTreeMap<String, String>, platform: Platform) -> Option<PathBuf> {
    home_dir_with(platform, |k| {
        lookup_var(vars, k, platform).map(str::to_owned)
    })
}

#[must_use]
pub fn current_home_dir() -> Option<PathBuf> {
    home_dir_with(Platform::current(), |k| std::env::var(k).ok())
}

fn home_from_vars(vars: &BTreeMap<String, String>, platform: Platform) -> PathBuf {
    home_dir_from_vars(vars, platform).unwrap_or_else(|| PathBuf::from("."))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn vars_of<const N: usize>(pairs: [(&str, &str); N]) -> BTreeMap<String, String> {
        pairs
            .into_iter()
            .map(|(k, v)| (k.to_owned(), v.to_owned()))
            .collect()
    }

    #[test]
    fn windows_env_lookup_is_case_insensitive_and_skips_blank_duplicates() {
        let env = HookEnv::with_paths("C:\\Users\\dev", "C:\\work")
            .with_platform(Platform::Windows)
            .with_var("APPDATA", "   ")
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

    #[test]
    fn home_dir_from_vars_follows_windows_and_unix_precedence() {
        let both = vars_of([
            ("HOME", "/msys/home/dev"),
            ("USERPROFILE", "C:\\Users\\dev"),
            ("HOMEDRIVE", "D:"),
            ("HOMEPATH", "\\Users\\alt"),
        ]);
        assert_eq!(
            home_dir_from_vars(&both, Platform::Windows),
            Some(PathBuf::from("C:\\Users\\dev"))
        );
        assert_eq!(
            home_dir_from_vars(&both, Platform::Linux),
            Some(PathBuf::from("/msys/home/dev"))
        );

        let drive_path = vars_of([
            ("USERPROFILE", ""),
            ("HomeDrive", "C:"),
            ("HomePath", "\\Users\\dev"),
            ("HOME", "/msys/home/dev"),
        ]);
        assert_eq!(
            home_dir_from_vars(&drive_path, Platform::Windows),
            Some(PathBuf::from("C:\\Users\\dev"))
        );
        assert_eq!(
            home_dir_from_vars(&drive_path, Platform::MacOs),
            Some(PathBuf::from("/msys/home/dev"))
        );

        let partial = vars_of([("HOMEDRIVE", "C:"), ("Home", "C:\\Users\\fallback")]);
        assert_eq!(
            home_dir_from_vars(&partial, Platform::Windows),
            Some(PathBuf::from("C:\\Users\\fallback"))
        );
        assert_eq!(home_dir_from_vars(&partial, Platform::Linux), None);

        let blank_shadow = vars_of([("USERPROFILE", "  "), ("UserProfile", "C:\\Users\\mixed")]);
        assert_eq!(
            home_dir_from_vars(&blank_shadow, Platform::Windows),
            Some(PathBuf::from("C:\\Users\\mixed"))
        );

        let empty = vars_of([("USERPROFILE", ""), ("HOME", "   ")]);
        assert_eq!(home_dir_from_vars(&empty, Platform::Windows), None);
        assert_eq!(
            home_from_vars(&empty, Platform::Windows),
            PathBuf::from(".")
        );
    }

    #[test]
    fn windows_hook_env_resolves_appdata_fallback_config_dir_and_hook_binary() {
        let win_default =
            HookEnv::with_paths("C:\\Users\\dev", "C:\\work").with_platform(Platform::Windows);
        assert_eq!(
            win_default.appdata_dir(),
            PathBuf::from("C:\\Users\\dev")
                .join("AppData")
                .join("Roaming")
        );
        assert_eq!(
            win_default.config_dir(),
            PathBuf::from("C:\\Users\\dev").join(".config").join("aclp")
        );
        assert_eq!(
            win_default.hook_binary_path(),
            PathBuf::from("C:\\Users\\dev")
                .join(".config")
                .join("aclp")
                .join("bin")
                .join("aclp-hook.exe")
        );

        let win_custom = win_default
            .clone()
            .with_var("aclp_config_dir", "D:\\aclp-cfg");
        assert_eq!(win_custom.config_dir(), PathBuf::from("D:\\aclp-cfg"));
        assert_eq!(
            win_custom.hook_binary_path(),
            PathBuf::from("D:\\aclp-cfg")
                .join("bin")
                .join("aclp-hook.exe")
        );

        let unix = HookEnv::with_paths("/home/dev", "/work").with_platform(Platform::Linux);
        assert_eq!(
            unix.hook_binary_path(),
            PathBuf::from("/home/dev/.config/aclp/bin/aclp-hook")
        );
    }
}
