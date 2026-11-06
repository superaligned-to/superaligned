use std::path::Path;

use memory_service::env_compat::Env;

use crate::harness::plan::path_join;

pub fn ui_app_dir() -> String {
    if let Ok(exe) = std::env::current_exe() {
        for anc in exe.ancestors().skip(1) {
            let cand = anc.join("apps").join("ui");
            if cand.join("package.json").exists() {
                return cand.to_string_lossy().into_owned();
            }
        }
    }
    let cwd = std::env::current_dir()
        .map(|p| p.to_string_lossy().into_owned())
        .unwrap_or_else(|_| ".".to_owned());
    path_join(&[&cwd, "apps", "ui"])
}

pub fn flag_value(argv: &[String], flag: &str) -> Option<String> {
    crate::args::flag_value(argv, flag)
}

pub fn resolve_path(target: &str) -> String {
    let joined = if Path::new(target).is_absolute() {
        path_join(&[target])
    } else {
        let cwd = std::env::current_dir()
            .map(|p| p.to_string_lossy().into_owned())
            .unwrap_or_else(|_| "/".to_owned());
        path_join(&[&cwd, target])
    };
    if joined.len() > 1 {
        joined.trim_end_matches('/').to_owned()
    } else {
        joined
    }
}

pub fn resolve_ui_dir(argv: &[String], flag: &str, fallback: &str, env: &Env) -> String {
    let from_env = env.get("MEMORY_UI_DIR").cloned();
    let chosen = flag_value(argv, flag)
        .or(from_env)
        .unwrap_or_else(|| fallback.to_owned());
    resolve_path(&chosen)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::strs;
    use memory_service::env_compat::env_of;

    #[test]
    fn the_default_ui_directory_is_the_sibling_app() {
        let d = ui_app_dir();
        assert!(d.ends_with("/ui"));
        assert!(d.contains("/apps/"));
    }

    #[test]
    fn a_flag_value_must_exist_and_must_not_be_the_next_flag() {
        assert_eq!(
            flag_value(&strs(&["--dir", "/x"]), "--dir"),
            Some("/x".to_owned())
        );
        assert_eq!(flag_value(&strs(&["--dir"]), "--dir"), None);
        assert_eq!(flag_value(&strs(&["--dir", "--dev"]), "--dir"), None);
        assert_eq!(flag_value(&strs(&["--dev"]), "--dir"), None);
    }

    #[test]
    fn the_flag_wins_over_the_environment_which_wins_over_the_fallback() {
        let env = env_of([("MEMORY_UI_DIR", "/env")]);
        assert_eq!(
            resolve_ui_dir(&strs(&["--ui-dir", "/flag"]), "--ui-dir", "/fallback", &env),
            "/flag"
        );
        assert_eq!(resolve_ui_dir(&[], "--ui-dir", "/fallback", &env), "/env");
        assert_eq!(
            resolve_ui_dir(&[], "--ui-dir", "/fallback", &Env::new()),
            "/fallback"
        );
        assert_eq!(resolve_path("rel"), resolve_path("./rel/../rel"));
        assert!(
            Path::new(&resolve_ui_dir(
                &strs(&["--ui-dir", "rel"]),
                "--ui-dir",
                "/fallback",
                &Env::new()
            ))
            .is_absolute()
        );
    }
}
