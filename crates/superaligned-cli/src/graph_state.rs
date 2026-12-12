use std::fs;
use std::path::Path;

use superaligned_engine::core::access::GraphName;
use superaligned_engine::core::compat::{env_value, state_dir};

use crate::private_file::write_private;
use crate::sys::Sys;

pub const DEFAULT_GRAPH: &str = "default";

#[must_use]
pub fn graph_file_path(home: &str) -> String {
    format!("{}/graph", state_dir(home))
}

pub fn parse_graph_name(raw: &str) -> Result<GraphName, String> {
    GraphName::parse(raw).ok_or_else(|| {
        format!(
            "invalid graph name '{raw}' (must start with a lowercase letter and use only lowercase letters, digits, or _)"
        )
    })
}

#[must_use]
pub fn read_saved_graph(home: &str) -> Option<String> {
    let raw = fs::read_to_string(graph_file_path(home)).ok()?;
    let trimmed = raw.trim();
    GraphName::parse(trimmed).map(|g| g.as_str().to_owned())
}

pub fn active_graph(sys: &Sys) -> Result<String, String> {
    if let Some(raw) = env_value(&sys.env, "SUPERALIGNED_GRAPH") {
        let trimmed = raw.trim();
        if !trimmed.is_empty() {
            let parsed = GraphName::parse(trimmed).ok_or_else(|| {
                format!(
                    "invalid SUPERALIGNED_GRAPH '{trimmed}' (must start with a lowercase letter and use only lowercase letters, digits, or _)"
                )
            })?;
            return Ok(parsed.as_str().to_owned());
        }
    }
    Ok(read_saved_graph(&sys.home).unwrap_or_else(|| DEFAULT_GRAPH.to_owned()))
}

pub fn write_saved_graph(home: &str, name: &str) -> Result<(), String> {
    let parsed = parse_graph_name(name)?;
    let path = graph_file_path(home);
    if let Some(parent) = Path::new(&path).parent() {
        fs::create_dir_all(parent).map_err(|e| format!("{}: {e}", parent.display()))?;
    }
    write_private(&path, &format!("{}\n", parsed.as_str())).map_err(|e| format!("{path}: {e}"))
}

pub fn clear_saved_graph_if_matches(home: &str, name: &str) -> Result<bool, String> {
    if read_saved_graph(home).as_deref() != Some(name) {
        return Ok(false);
    }
    let path = graph_file_path(home);
    match fs::remove_file(&path) {
        Ok(()) => Ok(true),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(false),
        Err(e) => Err(format!("{path}: {e}")),
    }
}

#[cfg(test)]
mod tests {
    use superaligned_engine::core::compat::Env;

    use super::*;

    fn temp_sys(tag: &str) -> Sys {
        let dir = std::env::temp_dir().join(format!(
            "sa-graph-state-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _ = fs::create_dir_all(&dir);
        let h = dir.to_string_lossy().into_owned();
        Sys {
            home: h.clone(),
            cwd: h,
            env: Env::new(),
        }
    }

    #[test]
    fn active_graph_follows_env_file_then_default_precedence() {
        let mut sys = temp_sys("prec");
        assert_eq!(active_graph(&sys), Ok("default".to_owned()));

        write_saved_graph(&sys.home, "ops").unwrap_or_else(|e| panic!("{e}"));
        #[cfg(unix)]
        assert_eq!(
            crate::platform::mode(Path::new(&graph_file_path(&sys.home))),
            Some(0o600)
        );
        assert_eq!(active_graph(&sys), Ok("ops".to_owned()));

        sys.env
            .insert("SUPERALIGNED_GRAPH".to_owned(), "  eng  ".to_owned());
        assert_eq!(active_graph(&sys), Ok("eng".to_owned()));

        sys.env
            .insert("SUPERALIGNED_GRAPH".to_owned(), "   ".to_owned());
        assert_eq!(active_graph(&sys), Ok("ops".to_owned()));

        sys.env
            .insert("SUPERALIGNED_GRAPH".to_owned(), "BAD-NAME".to_owned());
        assert!(active_graph(&sys).is_err());

        sys.env.remove("SUPERALIGNED_GRAPH");
        let _ = fs::write(graph_file_path(&sys.home), "INVALID NAME\n");
        assert_eq!(read_saved_graph(&sys.home), None);
        assert_eq!(active_graph(&sys), Ok("default".to_owned()));

        let _ = fs::remove_dir_all(&sys.home);
    }

    #[test]
    fn write_rejects_invalid_names_and_clear_only_removes_matching_graph() {
        let sys = temp_sys("clear");
        assert!(write_saved_graph(&sys.home, "Bad-Graph").is_err());

        write_saved_graph(&sys.home, "ops").unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(clear_saved_graph_if_matches(&sys.home, "other"), Ok(false));
        assert_eq!(read_saved_graph(&sys.home).as_deref(), Some("ops"));

        assert_eq!(clear_saved_graph_if_matches(&sys.home, "ops"), Ok(true));
        assert!(!Path::new(&graph_file_path(&sys.home)).exists());
        assert_eq!(active_graph(&sys), Ok("default".to_owned()));

        let _ = fs::remove_dir_all(&sys.home);
    }
}
