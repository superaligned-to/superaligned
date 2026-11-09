use std::path::Path;

use memory_core::entity_alias::{AliasBook, Stamp, Verdict, build_alias_table, normalize_entity};
use memory_service::config::Config;
use memory_service::entity_alias::{commit_alias_book, read_alias_log};

use crate::commands::store_write::now_iso;
use crate::result::CommandResult;

const USAGE: &str = "usage: memory alias list|remove <name> [--namespace <ns>]";

fn namespace<'a>(cfg: &'a Config, args: &'a [String]) -> &'a str {
    args.iter()
        .position(|a| a == "--namespace")
        .and_then(|i| args.get(i + 1))
        .map_or(cfg.default_namespace.as_str(), String::as_str)
}

pub async fn run_alias(cfg: &Config, args: &[String]) -> CommandResult {
    let ns = namespace(cfg, args);
    let dir = Path::new(&cfg.data_dir);

    match args.first().map(String::as_str) {
        Some("list") => list(dir, ns).await,
        Some("remove") => match args.get(1).filter(|a| !a.starts_with("--")) {
            Some(name) => remove(dir, ns, name).await,
            None => CommandResult::fail(vec![USAGE.to_owned()]),
        },
        _ => CommandResult::fail(vec![USAGE.to_owned()]),
    }
}

fn show(text: &str) -> String {
    text.chars()
        .flat_map(|c| {
            if c.is_control() {
                c.escape_default().collect::<Vec<char>>()
            } else {
                vec![c]
            }
        })
        .collect()
}

async fn list(dir: &Path, ns: &str) -> CommandResult {
    let log = match read_alias_log(dir, ns).await {
        Ok(log) => log,
        Err(err) => return CommandResult::fail(vec![err.to_string()]),
    };
    let table = build_alias_table(&log);
    let lines: Vec<String> = table
        .entries()
        .iter()
        .filter(|e| e.verdict == Verdict::Same)
        .filter(|e| {
            table.direct_target(&e.from).as_deref() == Some(normalize_entity(&e.to).as_str())
        })
        .map(|e| {
            format!(
                "{} -> {}\t{}\t{}",
                show(&e.from),
                show(&e.to),
                show(&e.at),
                show(e.reason.as_deref().unwrap_or(""))
            )
        })
        .collect();

    if lines.is_empty() {
        return CommandResult::ok(vec![format!("no aliases in {ns}")]);
    }

    CommandResult::ok(lines)
}

async fn remove(dir: &Path, ns: &str, name: &str) -> CommandResult {
    let log = match read_alias_log(dir, ns).await {
        Ok(log) => log,
        Err(err) => return CommandResult::fail(vec![err.to_string()]),
    };
    let mut book = AliasBook::new(log);
    let stamp = Stamp {
        at: now_iso(),
        batch: "cli".to_owned(),
        note: "memory alias remove".to_owned(),
    };
    let prev = match book.remove(name, &stamp) {
        Ok(prev) => prev,
        Err(err) => return CommandResult::fail(vec![err.to_string()]),
    };

    if let Err(err) = commit_alias_book(dir, ns, &book).await {
        return CommandResult::fail(vec![err.to_string()]);
    }

    CommandResult::ok(vec![match prev {
        Some(prev) => format!("removed {name}; restored {name} -> {prev}"),
        None => format!("removed {name}"),
    }])
}

#[cfg(test)]
mod tests {
    use super::*;
    use memory_core::js_json::JsonValue;
    use memory_service::config::parse_config;
    use memory_service::env_compat::Env;

    fn cfg_in(dir: &Path) -> Config {
        let mut cfg = parse_config(&JsonValue::Object(Vec::new()), &Env::new(), "/home/x")
            .unwrap_or_else(|e| panic!("{e}"));

        cfg.data_dir = dir.to_string_lossy().into_owned();

        cfg
    }

    fn tmp() -> std::path::PathBuf {
        std::env::temp_dir().join(format!("memory-alias-cli-{}", uuid::Uuid::new_v4()))
    }

    fn args(items: &[&str]) -> Vec<String> {
        items.iter().map(|s| (*s).to_owned()).collect()
    }

    fn stamp(batch: &str) -> Stamp {
        Stamp {
            at: "2026-11-09T12:00:00.000Z".to_owned(),
            batch: batch.to_owned(),
            note: "n1".to_owned(),
        }
    }

    async fn seed(cfg: &Config, ns: &str) {
        let mut book = AliasBook::new(Vec::new());

        assert_eq!(book.stage("auth", "module:auth", &stamp("b1")), Ok(()));
        assert_eq!(book.stage("auth", "library:auth0", &stamp("b2")), Ok(()));
        commit_alias_book(Path::new(&cfg.data_dir), ns, &book)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
    }

    #[tokio::test]
    async fn list_shows_the_current_alias_with_its_origin() {
        let dir = tmp();
        let cfg = cfg_in(&dir);

        seed(&cfg, &cfg.default_namespace).await;

        let res = run_alias(&cfg, &args(&["list"])).await;

        assert_eq!(res.exit_code, 0);
        assert_eq!(res.out.len(), 1);
        assert!(
            res.out[0].starts_with("auth -> library:auth0\t"),
            "{:?}",
            res.out
        );
        assert!(res.out[0].contains("batch b2; note n1"));
    }

    #[tokio::test]
    async fn list_with_no_aliases_says_so() {
        let dir = tmp();
        let cfg = cfg_in(&dir);
        let res = run_alias(&cfg, &args(&["list", "--namespace", "team"])).await;

        assert_eq!(res.exit_code, 0);
        assert_eq!(res.out, ["no aliases in team"]);
    }

    #[tokio::test]
    async fn remove_restores_the_previous_target() {
        let dir = tmp();
        let cfg = cfg_in(&dir);

        seed(&cfg, &cfg.default_namespace).await;

        let res = run_alias(&cfg, &args(&["remove", "auth"])).await;

        assert_eq!(res.exit_code, 0);
        assert_eq!(res.out, ["removed auth; restored auth -> module:auth"]);

        let after = run_alias(&cfg, &args(&["list"])).await;

        assert!(
            after.out[0].starts_with("auth -> module:auth\t"),
            "{:?}",
            after.out
        );

        let again = run_alias(&cfg, &args(&["remove", "auth"])).await;

        assert_eq!(again.out, ["removed auth"]);
        assert_eq!(
            run_alias(&cfg, &args(&["list"])).await.out,
            [format!("no aliases in {}", cfg.default_namespace)]
        );
    }

    #[tokio::test]
    async fn remove_is_scoped_to_the_namespace() {
        let dir = tmp();
        let cfg = cfg_in(&dir);

        seed(&cfg, "team").await;

        let other = run_alias(&cfg, &args(&["remove", "auth"])).await;

        assert_eq!(other.exit_code, 1);
        assert_eq!(other.err, ["auth is not an alias"]);

        let team = run_alias(&cfg, &args(&["remove", "auth", "--namespace", "team"])).await;

        assert_eq!(team.exit_code, 0);
    }

    #[tokio::test]
    async fn a_bad_command_prints_the_usage() {
        let cfg = cfg_in(&tmp());

        assert_eq!(run_alias(&cfg, &args(&[])).await.exit_code, 1);
        assert_eq!(run_alias(&cfg, &args(&["remove"])).await.err, [USAGE]);
        assert_eq!(run_alias(&cfg, &args(&["merge"])).await.err, [USAGE]);
    }

    #[test]
    fn control_characters_are_escaped_in_a_listing() {
        assert_eq!(show("a\u{1b}[2Jb\nc"), "a\\u{1b}[2Jb\\nc");
    }
}
