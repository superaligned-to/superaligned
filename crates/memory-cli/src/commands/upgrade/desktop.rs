use std::path::{Path, PathBuf};

pub const OLD_ID: &str = "to.superaligned.memory";
pub const NEW_ID: &str = "to.superaligned.bfm";

pub fn roots(home: &str, mac: bool) -> Vec<PathBuf> {
    let h = Path::new(home);
    if mac {
        ["Application Support", "Caches", "Logs", "WebKit"]
            .iter()
            .map(|d| h.join("Library").join(d))
            .collect()
    } else {
        [".config", ".local/share", ".cache"]
            .iter()
            .map(|d| h.join(d))
            .collect()
    }
}

fn has_content(p: &Path) -> bool {
    std::fs::symlink_metadata(p).is_ok_and(|m| !m.is_dir()) || {
        std::fs::read_dir(p).is_ok_and(|mut d| d.next().is_some())
    }
}

pub fn pairs(home: &str, mac: bool) -> Vec<(PathBuf, PathBuf)> {
    roots(home, mac)
        .into_iter()
        .map(|r| (r.join(OLD_ID), r.join(NEW_ID)))
        .filter(|(old, _)| std::fs::symlink_metadata(old).is_ok())
        .collect()
}

pub fn refusals(home: &str, mac: bool) -> Vec<String> {
    pairs(home, mac)
        .into_iter()
        .filter(|(_, new)| has_content(new))
        .map(|(old, new)| {
            format!(
                "desktop: {} exists and is not empty; refusing to merge it with {}",
                new.display(),
                old.display()
            )
        })
        .collect()
}

pub fn describe(home: &str, mac: bool) -> Vec<String> {
    let found = pairs(home, mac);
    if found.is_empty() {
        return vec![
            "desktop: no app folders under the earlier identifier, nothing to do".to_owned(),
        ];
    }
    let mut out: Vec<String> = found
        .iter()
        .map(|(old, new)| format!("desktop: move {} to {}", old.display(), new.display()))
        .collect();
    out.push(format!(
        "desktop: the app bundle identifier is {NEW_ID} from this release; undo by moving the folders back"
    ));
    out
}

pub fn apply(home: &str, mac: bool) -> Result<Vec<String>, String> {
    let found = pairs(home, mac);
    if found.is_empty() {
        return Ok(describe(home, mac));
    }
    let mut out = Vec::new();
    for (old, new) in found {
        if std::fs::symlink_metadata(&new).is_ok() {
            std::fs::remove_dir(&new).map_err(|e| format!("{}: {e}", new.display()))?;
        }
        std::fs::rename(&old, &new)
            .map_err(|e| format!("could not move {} to {}: {e}", old.display(), new.display()))?;
        out.push(format!(
            "desktop: moved {} to {}",
            old.display(),
            new.display()
        ));
    }
    Ok(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> String {
        let p = std::env::temp_dir().join(format!("bfm-up-desk-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&p).unwrap_or_else(|e| panic!("{e}"));
        p.to_string_lossy().into_owned()
    }

    #[test]
    fn app_folders_move_to_the_new_identifier_once() {
        for mac in [true, false] {
            let h = home();
            let root = &roots(&h, mac)[0];
            std::fs::create_dir_all(root.join(OLD_ID)).unwrap_or_else(|e| panic!("{e}"));
            std::fs::write(root.join(OLD_ID).join("desktop.toml"), "poll_secs = 9\n")
                .unwrap_or_else(|e| panic!("{e}"));
            assert!(describe(&h, mac)[0].contains("move"));
            assert!(root.join(OLD_ID).exists(), "a dry run changes nothing");
            apply(&h, mac).unwrap_or_else(|e| panic!("{e}"));
            assert_eq!(
                std::fs::read_to_string(root.join(NEW_ID).join("desktop.toml")).unwrap_or_default(),
                "poll_secs = 9\n"
            );
            assert!(!root.join(OLD_ID).exists());
            assert!(describe(&h, mac)[0].contains("nothing to do"));
            let _ = std::fs::remove_dir_all(&h);
        }
    }

    #[test]
    fn a_non_empty_new_folder_is_refused() {
        let h = home();
        let root = &roots(&h, true)[0];
        std::fs::create_dir_all(root.join(OLD_ID)).unwrap_or_else(|e| panic!("{e}"));
        std::fs::create_dir_all(root.join(NEW_ID)).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(root.join(NEW_ID).join("x"), "1").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(refusals(&h, true).len(), 1);
        let _ = std::fs::remove_dir_all(&h);
    }
}
