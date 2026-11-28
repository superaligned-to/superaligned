use std::path::Path;

use bfm_engine::service::config::{load_config_file, parse_config, read_config_path};

use crate::args::{has, index_of};
use crate::pg_embedded::{Layout, read_install, run_install};
use crate::private_file::write_private;
use crate::result::CommandResult;
use crate::sys::Sys;

const USAGE: &str = "usage: bfm init [--path <file>] [--force] [--no-postgres]";

const DEFAULT_CONFIG: &str = r#"data_dir = "~/.bfm/data"
listen_address = "127.0.0.1"
listen_port = 8787
storage_driver = "postgres-embedded"
embedding_driver = "none"
backup_driver = "filesystem"
backup_dir = "~/.bfm/backups/auto"
"#;

pub async fn run_init(argv: &[String], sys: &Sys) -> CommandResult {
    if has(argv, "--help") || has(argv, "-h") {
        return CommandResult::ok(vec![USAGE.to_owned()]);
    }
    let force = has(argv, "--force");
    let skip_pg = has(argv, "--no-postgres");
    let target = if let Some(i) = index_of(argv, "--path") {
        let Some(p) = argv.get(i + 1) else {
            return CommandResult::fail(vec![USAGE.to_owned()]);
        };
        p.clone()
    } else {
        match read_config_path(argv, &sys.cwd, &sys.home) {
            Ok(p) => p,
            Err(e) => return CommandResult::fail(vec![e.text().to_owned()]),
        }
    };

    let target_path = Path::new(&target);
    if target_path.exists() && !force {
        return CommandResult::fail(vec![format!(
            "{target} already exists; pass --force to overwrite"
        )]);
    }

    if let Some(parent) = target_path.parent()
        && !parent.as_os_str().is_empty()
        && let Err(e) = std::fs::create_dir_all(parent)
    {
        return CommandResult::fail(vec![format!("could not create {}: {e}", parent.display())]);
    }
    if let Err(e) = write_private(&target, DEFAULT_CONFIG) {
        return CommandResult::fail(vec![format!("could not write {target}: {e}")]);
    }

    let cfg = match load_config_file(&target, &sys.env, &sys.home, false) {
        Ok(c) => c,
        Err(e) => return CommandResult::fail(vec![e.text().to_owned()]),
    };
    let mut out = vec![format!("wrote {target} (mode 600)")];
    if !skip_pg {
        let l = Layout::at(&sys.home, &cfg.data_dir);
        let installed = read_install(&l)
            .ok()
            .flatten()
            .is_some_and(|i| crate::pg_embedded::dist::installed(&l.dist(&i.pg, &i.target)));
        if !installed {
            match run_install(&l).await {
                Ok(lines) => out.extend(lines),
                Err(e) => out.push(format!(
                    "embedded PostgreSQL not installed ({e}); run `bfm doctor --fix` later"
                )),
            }
        }
    }
    let _ = parse_config(&serde_json::json!({}), &sys.env, &sys.home);
    out.push(
        "next: edit bfm.toml if needed, then run `bfm service install` or `bfm serve`".to_owned(),
    );
    CommandResult::ok(out)
}
