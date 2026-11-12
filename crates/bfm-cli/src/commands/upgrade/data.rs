use std::path::{Path, PathBuf};

use bfm_service::config::{Config, StorageDriver};

use crate::pg_embedded::Layout;

pub const MIN_FREE: u64 = 256 << 20;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Plan {
    Absent,
    Done,
    Move,
    Refuse(String),
}

pub fn old_dir(home: &str) -> PathBuf {
    Path::new(home).join(".memory")
}

pub fn new_dir(home: &str) -> PathBuf {
    Path::new(home).join(".bfm")
}

fn empty_dir(p: &Path) -> bool {
    std::fs::read_dir(p).is_ok_and(|mut d| d.next().is_none())
}

pub fn plan(home: &str) -> Plan {
    let (old, new) = (old_dir(home), new_dir(home));
    let Ok(meta) = std::fs::symlink_metadata(&old) else {
        return Plan::Absent;
    };
    if meta.is_symlink() {
        let same = matches!(
            (std::fs::canonicalize(&old), std::fs::canonicalize(&new)),
            (Ok(a), Ok(b)) if a == b
        );
        if same {
            return Plan::Done;
        }
        return Plan::Refuse(format!(
            "{} is a symlink that does not point at {}; move its target to {} yourself",
            old.display(),
            new.display(),
            new.display()
        ));
    }
    if !meta.is_dir() {
        return Plan::Refuse(format!("{} is not a directory", old.display()));
    }
    match std::fs::symlink_metadata(&new) {
        Err(_) => Plan::Move,
        Ok(m) if m.is_dir() && empty_dir(&new) => Plan::Move,
        Ok(_) => Plan::Refuse(format!(
            "{} exists and is not empty; refusing to merge it with {}",
            new.display(),
            old.display()
        )),
    }
}

pub fn free_bytes(p: &Path) -> Option<u64> {
    let out = std::process::Command::new("df")
        .arg("-Pk")
        .arg(p)
        .output()
        .ok()
        .filter(|o| o.status.success())?;
    String::from_utf8_lossy(&out.stdout)
        .lines()
        .nth(1)?
        .split_whitespace()
        .nth(3)?
        .parse::<u64>()
        .ok()
        .map(|k| k * 1024)
}

pub fn check_space(
    home: &str,
    need: u64,
    free: &dyn Fn(&Path) -> Option<u64>,
) -> Result<(), String> {
    let Some(avail) = free(Path::new(home)) else {
        return Err(format!("could not read the free disk space under {home}"));
    };
    if avail < need {
        return Err(format!(
            "{home} has {} MB free and the upgrade needs {} MB",
            avail >> 20,
            need >> 20
        ));
    }
    Ok(())
}

fn dir_bytes(p: &Path) -> u64 {
    let Ok(rd) = std::fs::read_dir(p) else {
        return 0;
    };
    rd.flatten()
        .filter_map(|e| e.metadata().ok().map(|m| (e.path(), m)))
        .map(|(path, m)| {
            if m.is_dir() {
                dir_bytes(&path)
            } else if m.is_file() {
                m.len()
            } else {
                0
            }
        })
        .sum()
}

pub fn dump_estimate(cfg: &Config, home: &str, backup: bool) -> u64 {
    if !backup || cfg.storage_driver != StorageDriver::PostgresEmbedded {
        return 0;
    }
    dir_bytes(&Layout::at(home, &cfg.data_dir).cluster)
}

pub fn check_dump_space(
    home: &str,
    dump: u64,
    free: &dyn Fn(&Path) -> Option<u64>,
) -> Result<(), String> {
    check_space(home, dump + MIN_FREE, free).map_err(|e| {
        format!(
            "{e}: {} MB for the pre-upgrade dump and a {} MB margin",
            dump >> 20,
            MIN_FREE >> 20
        )
    })
}

pub fn describe(home: &str) -> Vec<String> {
    let (old, new) = (old_dir(home), new_dir(home));
    match plan(home) {
        Plan::Absent => vec![format!(
            "data: {} not found, nothing to move",
            old.display()
        )],
        Plan::Done => vec![format!(
            "data: {} already points at {}",
            old.display(),
            new.display()
        )],
        Plan::Refuse(e) => vec![format!("data: refused: {e}")],
        Plan::Move => vec![
            "data: no copy is made; the move is a rename inside one filesystem".to_owned(),
            format!(
                "data: move {} to {}, then leave a symlink at {} for one release",
                old.display(),
                new.display(),
                old.display()
            ),
            format!(
                "data: undo with: rm {} && mv {} {}",
                old.display(),
                new.display(),
                old.display()
            ),
        ],
    }
}

pub fn apply(home: &str) -> Result<Vec<String>, String> {
    let (old, new) = (old_dir(home), new_dir(home));
    if plan(home) != Plan::Move {
        return Ok(describe(home));
    }
    if std::fs::symlink_metadata(&new).is_ok() {
        std::fs::remove_dir(&new).map_err(|e| format!("{}: {e}", new.display()))?;
    }
    std::fs::rename(&old, &new)
        .map_err(|e| format!("could not move {} to {}: {e}", old.display(), new.display()))?;
    if let Err(e) = std::os::unix::fs::symlink(&new, &old) {
        let back = std::fs::rename(&new, &old);
        return Err(format!(
            "could not link {} to {}: {e}{}",
            old.display(),
            new.display(),
            if back.is_ok() {
                "; the directory is back where it was"
            } else {
                "; moving it back failed too"
            }
        ));
    }
    Ok(vec![format!(
        "data: moved {} to {} and left a symlink at {}",
        old.display(),
        new.display(),
        old.display()
    )])
}

#[cfg(test)]
mod tests {
    use super::*;

    fn home() -> String {
        let p = std::env::temp_dir().join(format!("bfm-up-data-{}", uuid::Uuid::new_v4()));
        std::fs::create_dir_all(&p).unwrap_or_else(|e| panic!("{e}"));
        p.to_string_lossy().into_owned()
    }

    fn put(path: &Path, body: &str) {
        if let Some(d) = path.parent() {
            std::fs::create_dir_all(d).unwrap_or_else(|e| panic!("{e}"));
        }
        std::fs::write(path, body).unwrap_or_else(|e| panic!("{e}"));
    }

    #[test]
    fn the_directory_moves_once_and_leaves_a_symlink() {
        let h = home();
        put(&old_dir(&h).join("memory.toml"), "x = 1\n");
        put(&old_dir(&h).join("state/a.json"), "{}");
        assert_eq!(plan(&h), Plan::Move);
        let dry = describe(&h);
        assert!(dry[0].contains("move") && old_dir(&h).join("memory.toml").is_file());
        apply(&h).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            std::fs::read_to_string(new_dir(&h).join("memory.toml")).unwrap_or_default(),
            "x = 1\n"
        );
        assert!(new_dir(&h).join("state/a.json").is_file());
        assert!(
            std::fs::symlink_metadata(old_dir(&h)).is_ok_and(|m| m.is_symlink()),
            "the old path is a symlink"
        );
        assert!(old_dir(&h).join("memory.toml").is_file());
        assert_eq!(plan(&h), Plan::Done);
        let again = apply(&h).unwrap_or_else(|e| panic!("{e}"));
        assert!(again[0].contains("already points"));
        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn a_non_empty_target_is_refused_and_nothing_moves() {
        let h = home();
        put(&old_dir(&h).join("memory.toml"), "x = 1\n");
        put(&new_dir(&h).join("other"), "keep");
        assert!(matches!(plan(&h), Plan::Refuse(m) if m.contains("not empty")));
        assert!(old_dir(&h).join("memory.toml").is_file());
        assert!(new_dir(&h).join("other").is_file());
        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn an_empty_target_is_replaced_and_a_missing_source_is_a_no_op() {
        let h = home();
        assert_eq!(plan(&h), Plan::Absent);
        std::fs::create_dir_all(new_dir(&h)).unwrap_or_else(|e| panic!("{e}"));
        put(&old_dir(&h).join("a"), "1");
        assert_eq!(plan(&h), Plan::Move);
        apply(&h).unwrap_or_else(|e| panic!("{e}"));
        assert!(new_dir(&h).join("a").is_file());
        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn a_foreign_symlink_is_refused() {
        let h = home();
        put(&Path::new(&h).join("elsewhere/a"), "1");
        std::os::unix::fs::symlink(Path::new(&h).join("elsewhere"), old_dir(&h))
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(matches!(plan(&h), Plan::Refuse(m) if m.contains("symlink")));
        let _ = std::fs::remove_dir_all(&h);
    }

    #[test]
    fn free_space_is_checked_before_anything_moves() {
        let h = home();
        assert!(check_space(&h, MIN_FREE, &|_| Some(MIN_FREE)).is_ok());
        let low = check_space(&h, MIN_FREE, &|_| Some(1 << 20)).err();
        assert!(low.is_some_and(|m| m.contains("1 MB free")));
        assert!(check_space(&h, 1, &|_| None).is_err());
        assert!(free_bytes(Path::new(&h)).is_some_and(|b| b > 0));
        let _ = std::fs::remove_dir_all(&h);
    }

    fn embedded_cfg(h: &str) -> Config {
        let raw = bfm_core::js_json::JsonValue::Object(
            [
                ("storage_driver", "postgres-embedded".to_owned()),
                ("embedding_api_key", "sk".to_owned()),
                ("data_dir", format!("{h}/.memory/data")),
            ]
            .into_iter()
            .map(|(k, v)| (k.to_owned(), bfm_core::js_json::JsonValue::String(v)))
            .collect(),
        );
        bfm_service::config::parse_config(&raw, &bfm_core::compat::Env::new(), h)
            .unwrap_or_else(|e| panic!("{}", e.text()))
    }

    #[test]
    fn the_dump_estimate_is_the_cluster_size_and_the_message_names_it() {
        let h = home();
        let cfg = embedded_cfg(&h);
        let pg = Path::new(&h).join(".memory/data/postgres/data");
        std::fs::create_dir_all(&pg).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(pg.join("a"), vec![0u8; 3 << 20]).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(pg.join("b"), vec![0u8; 2 << 20]).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(dump_estimate(&cfg, &h, true), 5 << 20);
        assert_eq!(dump_estimate(&cfg, &h, false), 0);
        let need = (5 << 20) + MIN_FREE;
        assert!(check_dump_space(&h, 5 << 20, &|_| Some(need)).is_ok());
        let low = check_dump_space(&h, 5 << 20, &|_| Some(need - 1)).err();
        assert!(low.is_some_and(
            |m| m.contains("5 MB for the pre-upgrade dump") && m.contains("256 MB margin")
        ),);
        let _ = std::fs::remove_dir_all(&h);
    }
}
