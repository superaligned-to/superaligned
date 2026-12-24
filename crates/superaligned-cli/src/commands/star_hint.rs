use std::fs::{OpenOptions, create_dir_all};
use std::path::Path;

use superaligned_engine::core::compat::state_dir;

use crate::sys::Sys;

const HINT: &str =
    "Useful? A star helps others find it: https://github.com/superaligned-to/superaligned";

#[must_use]
pub fn star_hint(argv: &[String], exit_code: i64, interactive: bool, sys: &Sys) -> Option<String> {
    let setup = matches!(argv.first()?.as_str(), "init" | "connect" | "install");
    let quiet = argv
        .iter()
        .any(|arg| matches!(arg.as_str(), "--json" | "--dry-run" | "--help" | "-h"));
    if !setup || quiet || !interactive || exit_code != 0 {
        return None;
    }
    let marker = format!("{}/star-hint", state_dir(&sys.home));
    create_dir_all(Path::new(&marker).parent()?).ok()?;
    OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(&marker)
        .ok()?;
    Some(HINT.to_owned())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn shows_once_after_a_successful_interactive_setup() {
        let home = std::env::temp_dir().join(format!("sa-star-hint-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&home);
        let sys = Sys {
            home: home.to_string_lossy().into_owned(),
            cwd: ".".to_owned(),
            env: Default::default(),
        };
        let args = |raw: &[&str]| raw.iter().map(|s| (*s).to_owned()).collect::<Vec<_>>();
        assert_eq!(star_hint(&args(&["init"]), 0, false, &sys), None);
        assert_eq!(star_hint(&args(&["init"]), 1, true, &sys), None);
        assert_eq!(star_hint(&args(&["recall", "x"]), 0, true, &sys), None);
        assert_eq!(
            star_hint(&args(&["connect", "--dry-run"]), 0, true, &sys),
            None
        );
        assert!(star_hint(&args(&["init"]), 0, true, &sys).is_some());
        assert_eq!(star_hint(&args(&["connect"]), 0, true, &sys), None);
        let _ = std::fs::remove_dir_all(&home);
    }
}
