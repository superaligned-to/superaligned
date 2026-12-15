use std::collections::BTreeMap;

pub type Env = BTreeMap<String, String>;

#[must_use]
pub fn env_of<const N: usize>(pairs: [(&str, &str); N]) -> Env {
    pairs
        .into_iter()
        .map(|(k, v)| (k.to_owned(), v.to_owned()))
        .collect()
}

#[must_use]
pub fn process_env() -> Env {
    let key = |k: String| {
        if cfg!(windows) {
            k.to_ascii_uppercase()
        } else {
            k
        }
    };
    std::env::vars().map(|(k, v)| (key(k), v)).collect()
}

#[must_use]
pub fn env_value_for(env: &Env, name: &str, windows: bool) -> Option<String> {
    if let Some(val) = env.get(name).filter(|v| !v.trim().is_empty()) {
        return Some(val.clone());
    }
    if windows {
        return env.iter().find_map(|(k, v)| {
            (k.eq_ignore_ascii_case(name) && !v.trim().is_empty()).then(|| v.clone())
        });
    }
    None
}

#[must_use]
pub fn env_value(env: &Env, name: &str) -> Option<String> {
    env_value_for(env, name, cfg!(windows))
}

#[must_use]
pub fn env_var(name: &str) -> Option<String> {
    env_value(&process_env(), name)
}

#[must_use]
pub fn home_dir_for(env: &Env, windows: bool) -> Option<String> {
    if windows {
        if let Some(profile) = env_value_for(env, "USERPROFILE", true) {
            return Some(profile);
        }
        if let (Some(drive), Some(path)) = (
            env_value_for(env, "HOMEDRIVE", true),
            env_value_for(env, "HOMEPATH", true),
        ) {
            return Some(format!("{drive}{path}"));
        }
        return env_value_for(env, "HOME", true);
    }
    ["HOME", "USERPROFILE"]
        .iter()
        .find_map(|k| env_value_for(env, k, false))
}

#[must_use]
pub fn home_dir(env: &Env) -> Option<String> {
    home_dir_for(env, cfg!(windows))
}

#[must_use]
pub fn state_dir(home: &str) -> String {
    format!("{}/.superaligned", home.trim_end_matches(['/', '\\']))
}

#[must_use]
pub fn home_config(home: &str) -> String {
    format!("{}/config.toml", state_dir(home))
}

#[must_use]
pub fn legacy_home_config(home: &str) -> String {
    format!("{}/bfm.toml", state_dir(home))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn unix_home_prefers_home_then_nonempty_userprofile() {
        let both = env_of([("HOME", "/h"), ("USERPROFILE", "C:\\Users\\u")]);
        assert_eq!(home_dir_for(&both, false).as_deref(), Some("/h"));
        let fallback = env_of([("HOME", "   "), ("USERPROFILE", "C:\\Users\\u")]);
        assert_eq!(
            home_dir_for(&fallback, false).as_deref(),
            Some("C:\\Users\\u")
        );
        let wrong_case = env_of([("home", "/h"), ("UserProfile", "C:\\Users\\u")]);
        assert_eq!(home_dir_for(&wrong_case, false), None);
        assert_eq!(home_dir_for(&env_of([("USERPROFILE", "  ")]), false), None);
    }

    #[test]
    fn windows_home_prefers_userprofile_then_homedrive_homepath_then_home_case_insensitively() {
        let all = env_of([
            ("HOME", "/msys/home/u"),
            ("USERPROFILE", "C:\\Users\\u"),
            ("HOMEDRIVE", "D:"),
            ("HOMEPATH", "\\Users\\alt"),
        ]);
        assert_eq!(home_dir_for(&all, true).as_deref(), Some("C:\\Users\\u"));
        assert_eq!(home_dir(&all), home_dir_for(&all, cfg!(windows)));

        let drive_path = env_of([
            ("USERPROFILE", "   "),
            ("HomeDrive", "C:"),
            ("homepath", "\\Users\\u"),
            ("HOME", "/msys/home/u"),
        ]);
        assert_eq!(
            home_dir_for(&drive_path, true).as_deref(),
            Some("C:\\Users\\u")
        );

        let partial_drive = env_of([("HOMEDRIVE", "C:"), ("Home", "C:\\Users\\fallback")]);
        assert_eq!(
            home_dir_for(&partial_drive, true).as_deref(),
            Some("C:\\Users\\fallback")
        );

        let shadowed_empty = env_of([
            ("USERPROFILE", ""),
            ("UserProfile", "C:\\Users\\mixed"),
            ("HOME", "/msys/home/u"),
        ]);
        assert_eq!(
            home_dir_for(&shadowed_empty, true).as_deref(),
            Some("C:\\Users\\mixed")
        );

        let empty = env_of([("USERPROFILE", " "), ("HOMEDRIVE", ""), ("HOME", "\t")]);
        assert_eq!(home_dir_for(&empty, true), None);
    }

    #[test]
    fn env_value_for_respects_platform_case_sensitivity_and_skips_blank_entries() {
        let env = env_of([
            ("APPDATA", "   "),
            ("AppData", "C:\\Users\\u\\AppData\\Roaming"),
        ]);
        assert_eq!(
            env_value_for(&env, "APPDATA", true).as_deref(),
            Some("C:\\Users\\u\\AppData\\Roaming")
        );
        assert_eq!(env_value_for(&env, "APPDATA", false), None);
        assert_eq!(
            env_value(&env, "APPDATA"),
            env_value_for(&env, "APPDATA", cfg!(windows))
        );
    }

    #[test]
    fn the_state_dir_and_config_live_under_dot_superaligned() {
        assert_eq!(state_dir("/h"), "/h/.superaligned");
        assert_eq!(state_dir("/h/"), "/h/.superaligned");
        assert_eq!(state_dir("C:\\Users\\u\\"), "C:\\Users\\u/.superaligned");
        assert_eq!(home_config("/h/"), "/h/.superaligned/config.toml");
    }
}
