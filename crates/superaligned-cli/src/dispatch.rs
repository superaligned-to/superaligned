use std::path::Path;

use superaligned_engine::service::config::{
    Config, expand_tilde_in, load_config_file, read_config_path,
};

use crate::args::{has, strip_config, without};
use crate::commands::{
    auth, config, consolidate, doctor, embeddings, entity, events, export, hook, import, init,
    install, mcp, memory, migrate, playbooks, serve, service, tidy, tool, uninstall, update,
    use_mode, worker,
};
use crate::renamed;
use crate::result::CommandResult;
use crate::sys::Sys;

pub fn usage() -> Vec<String> {
    crate::help::top(env!("CARGO_PKG_VERSION"))
}

const BOUND: [&str; 8] = [
    "connect",
    "disconnect",
    "install",
    "serve",
    "service",
    "start",
    "stop",
    "doctor",
];

fn resolved(cwd: &str, target: &str) -> std::path::PathBuf {
    let p = Path::new(target);
    if p.is_absolute() {
        p.to_path_buf()
    } else {
        Path::new(cwd).join(p)
    }
}

fn config_file(cwd: &str, home: &str, target: &str) -> std::path::PathBuf {
    resolved(cwd, &expand_tilde_in(target, home))
}

fn start_here(argv: Vec<String>) -> Vec<String> {
    if argv.first().is_none_or(|c| c != "start") || !has(&argv, "--here") {
        return argv;
    }
    let mut out = without(&argv, "--here");
    out[0] = "serve".to_owned();
    out
}

pub async fn main_fn(argv: &[String], sys: &Sys) -> CommandResult {
    let (explicit_config, stripped) = match strip_config(argv) {
        Ok((path, rest)) => (path, start_here(renamed::flags(rest))),
        Err(e) => return CommandResult::fail(vec![e]),
    };
    let Some(command) = stripped.first().map(String::as_str) else {
        return CommandResult {
            exit_code: 1,
            out: usage(),
            err: Vec::new(),
        };
    };
    if command == "--help" || command == "-h" {
        return CommandResult::ok(usage());
    }
    if command == "help" {
        let topic = &stripped[1..];
        if topic.is_empty() {
            return CommandResult::ok(usage());
        }
        let joined = topic.join(" ").replace("graph ontology", "graph schema");
        if let Some(pg) = crate::help::page(&joined) {
            return CommandResult::ok(crate::help::render_page(&pg));
        }
        if let Some(lines) = tool::help_for_words(topic) {
            return CommandResult::ok(lines);
        }
        return CommandResult::ok(usage());
    }
    if command == "--version" || command == "-V" {
        return CommandResult::ok(vec![format!("superaligned {}", env!("CARGO_PKG_VERSION"))]);
    }
    let rest = &stripped[1..];
    if command == "uninstall" {
        return CommandResult::fail(vec![
            "`superaligned uninstall` is gone; use `superaligned disconnect <agent>`".to_owned(),
        ]);
    }
    if command == "login" {
        return auth::run_login(rest, sys).await;
    }
    if command == "logout" {
        return auth::run_logout(rest, sys).await;
    }
    if command == "status" && has(rest, "--logs") {
        return worker::run_logs(&without(rest, "--logs"), sys);
    }
    if command == "status" {
        return auth::run_status(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "use" {
        return use_mode::run_use(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "migrate" {
        return migrate::run_migrate(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "init" {
        return init::run_init(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "config" {
        return config::run_config(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "embeddings" {
        return embeddings::run_embeddings(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "tidy" {
        return tidy::run(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "consolidate" {
        return consolidate::run_consolidate(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "update" {
        return update::run_update(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "hook" {
        return hook::run_hook(rest, sys).await;
    }
    if command == "mcp" {
        return mcp::run_mcp(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "worker" {
        return worker::run_worker(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "import" {
        let mut stdout = std::io::stdout();
        return import::run_import_with_progress(
            rest,
            explicit_config.as_deref(),
            sys,
            &mut stdout,
        )
        .await;
    }
    if command == "export" {
        return export::run_export(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "pack" {
        return export::run_pack(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "remember" {
        return memory::run_remember(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "memory" {
        return memory::run(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "search" {
        return memory::run_search(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "correct" {
        return memory::run_correct(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "forget" {
        return memory::run_forget(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "list" && has(rest, "--replaced") {
        let rest = without(rest, "--replaced");
        return memory::run_replaced(&rest, explicit_config.as_deref(), sys).await;
    }
    if command == "list" {
        return memory::run_list(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "show" && has(rest, "--related") {
        let rest = without(rest, "--related");
        return memory::run_neighbors(&rest, explicit_config.as_deref(), sys).await;
    }
    if command == "show" {
        return memory::run_get(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "entity" {
        return entity::run(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "playbook" || command == "playbooks" {
        return playbooks::run(rest, explicit_config.as_deref(), sys).await;
    }
    if command == "events" {
        return events::run(rest, explicit_config.as_deref(), sys).await;
    }
    if !BOUND.contains(&command)
        && let Some(res) = tool::run(&stripped, explicit_config.as_deref(), sys).await
    {
        return res;
    }
    if command == "disconnect" {
        return uninstall::run_uninstall(rest, sys);
    }
    if command == "doctor" && has(rest, "--retry") {
        return worker::run_retry(&without(rest, "--retry"), sys).await;
    }
    if (command == "connect" || command == "install")
        && (rest.is_empty() || has(rest, "--help") || has(rest, "-h"))
    {
        return install::run_install(None, rest, sys);
    }
    if command == "serve"
        && let Some(early) = serve::check_args(rest)
    {
        return early;
    }
    if command == "service"
        && let Some(early) = service::check_args(rest)
    {
        return early;
    }
    if matches!(command, "start" | "stop")
        && let Some(early) = service::check_start_args(command, rest)
    {
        return early;
    }
    if command == "doctor"
        && let Some(early) = doctor::check_args(rest)
    {
        return early;
    }
    let explicit = explicit_config.is_some();
    let config_path = match explicit_config {
        Some(p) => p,
        None => match read_config_path(&[], &sys.cwd, &sys.home) {
            Ok(p) => p,
            Err(err) => return CommandResult::fail(vec![err.text().to_owned()]),
        },
    };
    let has_config = explicit || resolved(&sys.cwd, &config_path).exists();
    let is_cloud = !explicit && crate::cloud::active(&sys.home).is_some();
    let action = matches!(command, "start" | "stop")
        .then(|| [service::action_of(command, rest, is_cloud, sys).to_owned()]);
    let (command, rest) = match &action {
        Some(words) => ("service", &words[..]),
        None => (command, rest),
    };
    if command == "service" && is_cloud {
        return service::run_cloud_worker_service(rest, sys).await;
    }
    if command == "doctor" && is_cloud && !(has_config && has(rest, "--fix")) {
        return doctor::run_cloud_doctor(sys).await;
    }
    if !has_config {
        if command == "connect" || command == "install" {
            let mut res = install::run_install(None, rest, sys);
            install::append_readiness_warning(None, rest, sys, &mut res).await;
            return res;
        }
        if command == "doctor" {
            return doctor::run_harness_doctor(sys);
        }
    }
    let cfg = match load_config_file(&config_path, &sys.env, true) {
        Ok(c) => c,
        Err(err) => {
            let mut e = vec![err.text().to_owned()];
            if !explicit {
                e.push("Run `superaligned init`, or pass --config <path>.".to_owned());
            }
            return CommandResult::fail(e);
        }
    };
    run_bound(command, rest, &cfg, &config_path, sys).await
}

async fn run_bound(
    command: &str,
    rest: &[String],
    cfg: &Config,
    config_path: &str,
    sys: &Sys,
) -> CommandResult {
    match command {
        "connect" | "install" => {
            let mut res = install::run_install(Some(cfg), rest, sys);
            install::append_readiness_warning(Some(cfg), rest, sys, &mut res).await;
            res
        }
        "serve" => {
            let path = config_file(&sys.cwd, &sys.home, config_path);
            serve::run_serve(cfg, rest, &path, &sys.home).await
        }
        "service" => service::run_service(cfg, rest, config_path, sys).await,
        "doctor" => doctor::run_doctor_cli(cfg, rest, sys).await,
        _ => {
            let mut e = vec![format!("unknown command: {command}")];
            e.extend(usage());
            CommandResult {
                exit_code: 1,
                out: Vec::new(),
                err: e,
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::args::strs;
    use crate::commands::{systemd, windows_service};

    #[test]
    fn the_serve_config_path_expands_tilde_like_the_loader() {
        assert_eq!(
            config_file("/w", "/h", "~/.superaligned/config.toml"),
            Path::new("/h/.superaligned/config.toml")
        );
        assert_eq!(config_file("/w", "/h", "c.toml"), Path::new("/w/c.toml"));
        assert_eq!(
            config_file("/w", "/h", "/etc/c.toml"),
            Path::new("/etc/c.toml")
        );
    }

    fn temp_sys(tag: &str) -> Sys {
        let dir = std::env::temp_dir().join(format!(
            "sa-dispatch-{tag}-{}-{}",
            std::process::id(),
            uuid::Uuid::new_v4()
        ));
        let _ = std::fs::create_dir_all(&dir);
        let h = dir.to_string_lossy().into_owned();
        Sys {
            home: h.clone(),
            cwd: h,
            env: superaligned_engine::core::compat::Env::new(),
        }
    }

    #[test]
    fn the_main_help_lists_the_plain_commands_in_order() {
        let text = crate::help::top_with(crate::paint::Paint::plain(), "1.0.0").join("\n");
        let mut groups: Vec<(&str, Vec<&str>)> = Vec::new();
        for line in text.lines() {
            if let Some(title) = line.strip_suffix(':') {
                groups.push((title, Vec::new()));
            } else if let (Some(row), Some((_, commands))) =
                (line.strip_prefix("  "), groups.last_mut())
                && !row.starts_with(' ')
            {
                commands.extend(row.split_whitespace().next());
            }
        }
        assert_eq!(
            groups[1..],
            [
                (
                    "Memory",
                    vec![
                        "recall", "search", "remember", "correct", "forget", "list", "show"
                    ]
                ),
                (
                    "Set up",
                    vec![
                        "init",
                        "login",
                        "logout",
                        "use",
                        "connect",
                        "disconnect",
                        "import",
                        "export"
                    ]
                ),
                (
                    "Look after",
                    vec![
                        "status", "doctor", "update", "start", "stop", "tidy", "config"
                    ]
                ),
                ("More", vec!["graph", "playbook"]),
            ],
            "{text}"
        );
    }

    #[tokio::test]
    async fn removed_commands_name_the_new_one_and_fail() {
        let sys = temp_sys("removed");
        for (old, new) in [
            (&["uninstall", "cursor"][..], "superaligned disconnect"),
            (&["memory", "briefs"], "superaligned list"),
        ] {
            let res = main_fn(&strs(old), &sys).await;
            assert_eq!(res.exit_code, 1, "{old:?}");
            assert_eq!(res.err.len(), 1, "{:?}", res.err);
            assert!(res.err[0].contains(new), "{:?}", res.err);
        }
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn new_names_answer_like_the_old_ones() {
        let sys = temp_sys("same");
        let dir = Path::new(&sys.home).join(".superaligned");
        std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
        std::fs::write(
            dir.join("worker.toml"),
            "server_url = \"http://127.0.0.1:1\"\naclp_port = 1\n",
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let url = ["--url", "http://127.0.0.1:1"];
        for (new, old, url) in [
            ("doctor --retry", "worker retry", &[][..]),
            ("status --logs", "worker logs", &[]),
            (
                "config embeddings status --json",
                "embeddings status --json",
                &url,
            ),
            ("list --replaced", "memory replaced", &url),
            ("show m1 --related", "memory neighbors m1", &url),
            ("search word", "memory search word", &url),
            ("graph show", "graph stats", &url),
            ("graph schema use base", "graph schema bind base", &url),
            ("playbook stats", "playbooks reuse", &url),
            ("playbook worked p1", "playbooks verify p1", &url),
            (
                "config learning --provider passthrough",
                "worker setup --provider passthrough",
                &[],
            ),
        ] {
            let mut said = Vec::new();
            for line in [new, old] {
                let args: Vec<&str> = line.split(' ').chain(url.iter().copied()).collect();
                let res = main_fn(&strs(&args), &sys).await;
                let text = [res.out, res.err].concat().join("\n");
                assert!(!text.contains("unknown"), "{line}: {text}");
                said.push((res.exit_code, text));
            }
            assert_eq!(said[0], said[1], "{new}");
        }
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn unified_config_flag_works_before_or_after_command_and_help_needs_no_config() {
        let sys = temp_sys("cfg");
        let target = format!("{}/custom.toml", sys.home);

        let init = main_fn(
            &strs(&[
                "--config",
                &target,
                "init",
                "--database-url",
                "postgres://u@127.0.0.1:5432/superaligned",
            ]),
            &sys,
        )
        .await;
        assert_eq!(init.exit_code, 0, "{:?}", init.err);
        assert!(Path::new(&target).exists());

        let connect = main_fn(
            &strs(&["connect", "cursor", &format!("--config={target}")]),
            &sys,
        )
        .await;
        assert_eq!(connect.exit_code, 0, "{:?}", connect.err);
        assert!(Path::new(&format!("{}/.cursor/mcp.json", sys.home)).exists());

        for cmd in [
            &["serve", "--help"][..],
            &["doctor", "--help"],
            &["service", "--help"],
            &["connect", "--help"],
            &["disconnect", "--help"],
            &["init", "--help"],
            &["use", "--help"],
            &["migrate", "--help"],
            &["migrate", "cloud", "--help"],
            &["status", "--help"],
            &["login", "--help"],
            &["logout", "--help"],
            &["config", "--help"],
            &["config", "show", "--help"],
            &["config", "enable", "--help"],
            &["config", "disable", "--help"],
            &["config", "set", "--help"],
            &["config", "reset", "--help"],
            &["update", "--help"],
            &["hook", "--help"],
            &["mcp", "--help"],
            &["worker", "--help"],
            &["worker", "status", "--help"],
            &["worker", "setup", "--help"],
            &["worker", "check", "--help"],
            &["worker", "logs", "--help"],
            &["worker", "retry", "--help"],
            &["import", "--help"],
            &["remember", "--help"],
            &["memory", "--help"],
            &["memory", "add", "--help"],
            &["memory", "get", "--help"],
            &["memory", "list", "--help"],
            &["memory", "search", "--help"],
            &["memory", "update", "--help"],
            &["memory", "correct", "--help"],
            &["memory", "retract", "--help"],
            &["memory", "forget", "--help"],
            &["memory", "link", "--help"],
            &["memory", "neighbors", "--help"],
            &["search", "--help"],
            &["correct", "--help"],
            &["forget", "--help"],
            &["list", "--help"],
            &["list", "--replaced", "--help"],
            &["show", "--help"],
            &["show", "--related", "--help"],
            &["export", "--help"],
            &["export", "--pack", "--help"],
            &["start", "--help"],
            &["start", "--here", "--help"],
            &["stop", "--help"],
            &["tidy", "--help"],
            &["status", "--logs", "--help"],
            &["doctor", "--retry", "--help"],
            &["config", "learning", "--help"],
            &["config", "embeddings", "--help"],
            &["graph", "schema", "use", "--help"],
            &["playbook", "worked", "--help"],
            &["entity", "--help"],
            &["entity", "add", "--help"],
            &["entity", "get", "--help"],
            &["entity", "list", "--help"],
            &["entity", "link", "--help"],
            &["entity", "close", "--help"],
            &["playbooks", "--help"],
            &["playbooks", "list", "--help"],
            &["playbooks", "show", "--help"],
            &["playbooks", "verify", "--help"],
            &["playbooks", "stale", "--help"],
            &["playbooks", "remove", "--help"],
            &["playbooks", "reuse", "--help"],
            &["events", "--help"],
            &["events", "emit", "--help"],
            &["events", "list", "--help"],
            &["events", "usage", "--help"],
        ] {
            let res = main_fn(&strs(cmd), &sys).await;
            assert_eq!(res.exit_code, 0, "{cmd:?}: {:?}", res.err);
        }

        for bad in [
            &["serve", "--bogus"][..],
            &["doctor", "--bogus"],
            &["service", "status", "--bogus"],
            &["init", "--path", &target],
            &["use", "--bogus"],
            &["migrate", "cloud", "--bogus"],
            &["config", "--bogus"],
            &["config", "show", "--bogus"],
            &["update", "--bogus"],
            &["worker", "status", "--bogus"],
            &["worker", "setup", "--bogus"],
            &["import", "openclaw", "--bogus"],
            &["mcp", "--bogus"],
            &["remember", "fact", "--bogus"],
            &["memory", "list", "--bogus"],
            &["search", "word", "--bogus"],
            &["forget", "mem-1", "--bogus"],
            &["list", "--bogus"],
            &["show", "mem-1", "--bogus"],
            &["start", "--bogus"],
            &["stop", "--bogus"],
            &["tidy", "--bogus"],
            &["export", "--bogus"],
            &["entity", "list", "--bogus"],
            &["playbooks", "list", "--bogus"],
            &["playbooks", "show", "pb-1", "--bogus"],
            &["playbooks", "verify", "pb-1", "--bogus"],
            &["playbooks", "stale", "pb-1", "--bogus"],
            &["playbooks", "remove", "pb-1", "--bogus"],
            &["playbooks", "reuse", "--bogus"],
            &["events", "emit", "style.approved", "--bogus"],
            &["events", "list", "--bogus"],
            &["events", "usage", "--bogus"],
        ] {
            let res = main_fn(&strs(bad), &sys).await;
            assert_eq!(res.exit_code, 1, "{bad:?}");
            assert!(
                res.err[0].contains("unknown flag:"),
                "{bad:?}: {:?}",
                res.err
            );
        }

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn dispatch_routes_remember_memory_entity_and_preserves_graph_batch_and_apply() {
        let seen: std::sync::Arc<std::sync::Mutex<Vec<(String, serde_json::Value)>>> =
            std::sync::Arc::new(std::sync::Mutex::new(Vec::new()));
        let seen_srv = std::sync::Arc::clone(&seen);
        let stub = crate::commands::test_http::serve(move |req| {
            let body = req.split("\r\n\r\n").nth(1).unwrap_or_default();
            let rpc: serde_json::Value =
                serde_json::from_str(body).unwrap_or(serde_json::Value::Null);
            let name = rpc
                .pointer("/params/name")
                .and_then(serde_json::Value::as_str)
                .unwrap_or_default()
                .to_owned();
            let args = rpc
                .pointer("/params/arguments")
                .cloned()
                .unwrap_or(serde_json::Value::Null);
            if let Ok(mut g) = seen_srv.lock() {
                g.push((name, args));
            }
            let payload = serde_json::json!({
                "revision": 1,
                "results": [{"kind": "written", "id": "mem-1", "superseded_ids": []}]
            })
            .to_string();
            (
                200,
                serde_json::json!({
                    "jsonrpc": "2.0",
                    "id": 1,
                    "result": {
                        "content": [{"type": "text", "text": payload}],
                        "isError": false
                    }
                })
                .to_string(),
            )
        })
        .await;

        let sys = temp_sys("mem-route");

        let r1 = main_fn(&strs(&["remember", "Ship daily", "--url", &stub.url]), &sys).await;
        assert_eq!(r1.exit_code, 0, "{:?}", r1.err);
        assert_eq!(r1.out, ["remembered mem-1 [fact] (rev 1)"]);

        let r2 = main_fn(
            &strs(&[
                "graph",
                "apply",
                r#"[{"op":"write","content":"batch ok","category":"fact"}]"#,
                "--url",
                &stub.url,
            ]),
            &sys,
        )
        .await;
        assert_eq!(r2.exit_code, 0, "{:?}", r2.err);

        let r3 = main_fn(
            &strs(&[
                "entity", "add", "person", "Ada", "Lovelace", "--url", &stub.url,
            ]),
            &sys,
        )
        .await;
        assert_eq!(r3.exit_code, 0, "{:?}", r3.err);

        let r4 = main_fn(
            &strs(&[
                "remember",
                "--url",
                &stub.url,
                "--",
                "Use",
                "--config",
                "/etc/superaligned.toml",
            ]),
            &sys,
        )
        .await;
        assert_eq!(r4.exit_code, 0, "{:?}", r4.err);

        let help_mem = main_fn(&strs(&["help", "memory", "correct"]), &sys).await;
        assert_eq!(help_mem.exit_code, 0);
        assert!(
            help_mem
                .out
                .join("\n")
                .contains("superaligned correct <id>")
        );

        let calls = seen.lock().map(|g| g.clone()).unwrap_or_default();
        assert_eq!(calls.len(), 4);
        assert_eq!(calls[0].0, "remember");
        assert_eq!(calls[0].1["content"], "Ship daily");
        assert_eq!(calls[1].0, "batch");
        assert_eq!(calls[1].1["operations"][0]["content"], "batch ok");
        assert_eq!(calls[2].0, "entity_create");
        assert_eq!(calls[2].1["name"], "Ada Lovelace");
        assert_eq!(calls[3].0, "remember");
        assert_eq!(calls[3].1["content"], "Use --config /etc/superaligned.toml");

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn cloud_mode_manages_only_the_worker_even_with_a_local_config() {
        let sys = temp_sys("cloud-service");
        let stub = crate::commands::test_http::serve(|_| (200, "{\"ok\":true}".to_owned())).await;
        crate::cloud::save(
            &sys.home,
            &crate::cloud::CloudProfile {
                url: stub.url.clone(),
                token: "tok".to_owned(),
                active: true,
                ..crate::cloud::CloudProfile::default()
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let write = |path: &Path, body: &str| {
            if let Some(dir) = path.parent() {
                std::fs::create_dir_all(dir).unwrap_or_else(|e| panic!("{e}"));
            }
            crate::private_file::write_private(&path.to_string_lossy(), body)
                .unwrap_or_else(|e| panic!("{e}"));
        };
        let dir = Path::new(&sys.home).join(".superaligned");
        write(
            &dir.join("config.toml"),
            "database_url = \"postgres://u@127.0.0.1:1/x\"\nlisten_port = 1\n",
        );
        write(
            &dir.join("worker.toml"),
            "server_url = \"http://127.0.0.1:8787\"\naclp_port = 1\n",
        );
        let run = async |args: &[&str]| {
            let res = main_fn(&strs(args), &sys).await;
            [res.out, res.err].concat().join("\n")
        };

        let memory = format!("memory: in Superaligned Cloud ({})", stub.url);
        for sub in ["install", "status", "restart", "stop", "uninstall"] {
            let shown = run(&["service", sub]).await;
            assert!(shown.starts_with(&memory), "{sub}: {shown}");
            assert!(!shown.contains("local server"), "{sub}: {shown}");
        }
        assert_eq!(service::services_installed(&sys), (false, false));
        assert_eq!(service::action_of("start", &[], true, &sys), "install");
        let shown = run(&["doctor"]).await;
        assert!(shown.contains("cloud health: ok"), "{shown}");
        assert!(!shown.contains("storage"), "{shown}");
        let shown = run(&["doctor", "--fix"]).await;
        assert!(shown.contains("storage"), "{shown}");

        let h = &sys.home;
        let (server, worker) = if cfg!(target_os = "macos") {
            (service::plist_path(h), service::worker_plist_path(h))
        } else if cfg!(windows) {
            let text = |p: std::path::PathBuf| p.to_string_lossy().into_owned();
            (
                text(windows_service::server_manifest_path(h)),
                text(windows_service::worker_manifest_path(h)),
            )
        } else {
            (systemd::unit_path(h), systemd::worker_unit_path(h))
        };
        write(Path::new(&server), "");
        write(Path::new(&worker), "");
        for (command, flags, action) in [
            ("start", &[][..], "start"),
            ("start", &["--again"], "restart"),
            ("stop", &[], "stop"),
            ("stop", &["--remove"], "uninstall"),
        ] {
            let flags = strs(flags);
            assert_eq!(service::action_of(command, &flags, true, &sys), action);
            assert_eq!(service::action_of(command, &flags, false, &sys), action);
        }
        for sub in ["install", "status", "restart", "stop"] {
            let shown = run(&["service", sub]).await;
            assert!(shown.contains("superaligned use cloud"), "{sub}: {shown}");
            assert!(shown.contains("superaligned use local"), "{sub}: {shown}");
        }
        run(&["service", "uninstall"]).await;
        assert_eq!(service::services_installed(&sys), (true, false));

        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[tokio::test]
    async fn dispatch_routes_doctor_and_service_to_local_when_cloud_inactive() {
        let sys = temp_sys("cloud-inactive");
        crate::cloud::save(
            &sys.home,
            &crate::cloud::CloudProfile {
                url: "https://platform.superaligned.to".to_owned(),
                token: "tok".to_owned(),
                user_email: Some("alice@example.com".to_owned()),
                active: false,
                ..crate::cloud::CloudProfile::default()
            },
        )
        .unwrap_or_else(|e| panic!("{e}"));

        let doc = main_fn(&strs(&["doctor"]), &sys).await;
        let doc_text = [doc.out.clone(), doc.err.clone()].concat().join("\n");
        assert!(!doc_text.contains("cloud:"), "{doc_text}");
        assert!(!doc_text.contains("platform.superaligned.to"), "{doc_text}");

        let svc = main_fn(&strs(&["service", "status"]), &sys).await;
        assert_eq!(svc.exit_code, 1);
        assert!(
            svc.err.join("\n").contains("superaligned init"),
            "{:?}",
            svc.err
        );

        let _ = std::fs::remove_dir_all(&sys.home);
    }
}
