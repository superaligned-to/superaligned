use std::collections::BTreeMap;
use std::sync::Arc;
use std::sync::atomic::{AtomicUsize, Ordering};

use serde::Deserialize;
use serde_json::{Value, json};
use superaligned_engine::core::compat::Env;

use super::*;
use crate::args::strs;
use crate::commands::test_http;
use crate::commands::worker::run_worker;
use crate::dispatch;

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StrictCuratorFileConfig {
    mode: Option<String>,
    base_url: Option<String>,
    model: Option<String>,
    api_key: Option<String>,
    timeout_ms: Option<u64>,
    max_items: Option<usize>,
    max_tokens: Option<usize>,
    ttl_secs: Option<u64>,
    min_interval_ms: Option<u64>,
    candidate_limit: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StrictLearningFileConfig {
    enabled: Option<bool>,
    correction_detection: Option<bool>,
    inferred_corroboration: Option<bool>,
    consolidation: Option<bool>,
    consolidation_interval_secs: Option<u64>,
    consolidation_batch_limit: Option<usize>,
    corroboration_threshold: Option<u32>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StrictGraphFileConfig {
    instructions: Option<String>,
}

#[derive(Debug, Default, Deserialize)]
#[serde(default, deny_unknown_fields)]
struct StrictWorkerFileConfig {
    server_url: Option<String>,
    token: Option<String>,
    provider: Option<String>,
    llm_base_url: Option<String>,
    llm_model: Option<String>,
    llm_api_key: Option<String>,
    harness_bin: Option<String>,
    aclp_listen_address: Option<String>,
    aclp_port: Option<u16>,
    aclp_token: Option<String>,
    allow_dm_in_groups: Option<bool>,
    capture_tools: Vec<String>,
    state_dir: Option<String>,
    idle_flush_ms: Option<u64>,
    max_concurrency: Option<usize>,
    concurrency: Option<usize>,
    inject_max_items: Option<usize>,
    inject_max_tokens: Option<usize>,
    inject_min_score: Option<f64>,
    mid_turn_injection: Option<bool>,
    session_instructions: Option<bool>,
    session_rules: Option<bool>,
    session_dedup: Option<bool>,
    strict_workspace: Option<bool>,
    min_relevance: Option<f64>,
    curator: StrictCuratorFileConfig,
    learning: StrictLearningFileConfig,
    default_graph: Option<String>,
    workspaces: BTreeMap<String, String>,
    agent_graphs: BTreeMap<String, String>,
    graphs: BTreeMap<String, StrictGraphFileConfig>,
}

fn parse_strict_worker_toml(raw: &str) -> StrictWorkerFileConfig {
    let val = superaligned_engine::core::toml_json::parse(raw)
        .unwrap_or_else(|e| panic!("invalid TOML: {e}\n{raw}"));
    serde_json::from_value(val)
        .unwrap_or_else(|e| panic!("failed WorkerFileConfig schema check: {e}\n{raw}"))
}

fn temp_sys(tag: &str) -> Sys {
    let dir = std::env::temp_dir().join(format!(
        "sa-config-{tag}-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4()
    ));
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
    let h = dir.to_string_lossy().into_owned();
    Sys {
        home: h.clone(),
        cwd: h,
        env: Env::new(),
    }
}

fn port_of(url: &str) -> u16 {
    url::Url::parse(url)
        .ok()
        .and_then(|u| u.port())
        .unwrap_or(0)
}

fn noop_restart(_sys: &Sys) -> Result<(), String> {
    Ok(())
}

fn with_worker_cfg(worker_cfg: &str, args: &[&str]) -> Vec<String> {
    let mut out = vec!["--worker-config".to_owned(), worker_cfg.to_owned()];
    out.extend(strs(args));
    out
}

#[tokio::test]
async fn config_show_handles_defaults_env_overrides_live_healthz_and_redacts_secrets() {
    let mut sys = temp_sys("show");
    let custom_cfg = Path::new(&sys.home).join("custom-worker.toml");
    let custom_str = custom_cfg.to_string_lossy().into_owned();

    let empty = run_config_with_restart(
        &with_worker_cfg(&custom_str, &[]),
        None,
        &sys,
        &noop_restart,
    )
    .await;
    assert_eq!(empty.exit_code, 0, "{:?}", empty.err);
    let empty_text = empty.out.join("\n");
    assert!(empty_text.contains("(missing)"), "{empty_text}");
    assert!(empty_text.contains("helper-model"), "{empty_text}");
    assert!(empty_text.contains("default (0.42)"), "{empty_text}");
    assert!(empty_text.contains("inject-max-items"), "{empty_text}");
    assert!(!empty_text.contains("inject-max-tokens"), "{empty_text}");
    assert!(empty_text.contains("config show --all"), "{empty_text}");

    let worker_srv = test_http::serve(|req| {
        if req.starts_with("GET /healthz ") {
            (
                200,
                json!({
                    "ok": true,
                    "version": "0.3.2",
                    "provider": "openai",
                    "model": "gpt-4.1-mini",
                    "default_graph": "default",
                    "spool_sessions": 0,
                    "spool_turns": 0,
                    "failed_turns": 0,
                    "features": {
                        "curator": "off",
                        "mid_turn_injection": true,
                        "session_dedup": true,
                        "strict_workspace": true,
                        "min_relevance": null,
                        "inject_max_items": 3,
                        "inject_max_tokens": 300,
                        "inject_min_score": 0.85
                    },
                    "curator": {
                        "mode": "off",
                        "runs": 0,
                        "queued": 0,
                        "delivered": 0,
                        "dropped_ungrounded": 0,
                        "dropped_dedup": 0,
                        "errors": 0,
                        "timeouts": 0
                    }
                })
                .to_string(),
            )
        } else {
            (404, "{}".to_owned())
        }
    })
    .await;
    let port = port_of(&worker_srv.url);

    let llm_secret = "sk-primary-super-secret-999";
    let curator_secret = "sk-curator-super-secret-888";
    std::fs::write(
        &custom_cfg,
        format!(
            "server_url = \"http://127.0.0.1:8787\"\naclp_port = {port}\nprovider = \"openai\"\nllm_base_url = \"https://api.openai.com/v1\"\nllm_model = \"gpt-4.1-mini\"\nllm_api_key = \"{llm_secret}\"\ndefault_graph = \"eng\"\nallow_dm_in_groups = true\ninject_max_items = 6\ninject_max_tokens = 900\ninject_min_score = 1.1\nmid_turn_injection = false\nsession_dedup = false\nstrict_workspace = false\nmin_relevance = 0.0\n\n[curator]\nmode = \"async\"\nbase_url = \"https://curator.example.com/v1\"\nmodel = \"gpt-4.1-nano\"\napi_key = \"{curator_secret}\"\ntimeout_ms = 5000\nmax_items = 2\nmax_tokens = 300\nttl_secs = 120\nmin_interval_ms = 0\ncandidate_limit = 20\n"
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let show = run_config_with_restart(
        &with_worker_cfg(&custom_str, &["show", "--all"]),
        None,
        &sys,
        &noop_restart,
    )
    .await;
    assert_eq!(show.exit_code, 0, "{:?}", show.err);
    let human = show.out.join("\n");
    assert!(human.contains("worker: running (version 0.3.2)"), "{human}");
    assert!(human.contains("inject-min-score"), "{human}");
    assert!(human.contains("off (0.0)"), "{human}");
    assert!(human.contains("configured"), "{human}");
    assert!(
        human.contains("the running worker uses other settings"),
        "{human}"
    );
    assert!(!human.contains(llm_secret), "{human}");
    assert!(!human.contains(curator_secret), "{human}");

    let show_json = run_config_with_restart(
        &with_worker_cfg(&custom_str, &["show", "--json"]),
        None,
        &sys,
        &noop_restart,
    )
    .await;
    assert_eq!(show_json.exit_code, 0, "{:?}", show_json.err);
    let json_text = show_json.out.join("\n");
    assert!(!json_text.contains(llm_secret), "{json_text}");
    assert!(!json_text.contains(curator_secret), "{json_text}");
    let doc: Value = serde_json::from_str(&json_text).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(doc["daemon"], "running");
    assert_eq!(doc["llm_api_key_set"], true);
    assert_eq!(doc["default_graph"], "eng");
    assert_eq!(doc["features"]["curator"], "async");
    assert_eq!(doc["features"]["mid_turn_injection"], false);
    assert_eq!(doc["features"]["session_dedup"], false);
    assert_eq!(doc["features"]["strict_workspace"], false);
    assert_eq!(doc["features"]["min_relevance"], 0.0);
    assert_eq!(doc["features"]["relevance_threshold_enabled"], false);
    assert_eq!(doc["features"]["inject_max_items"], 6);
    assert_eq!(doc["features"]["inject_max_tokens"], 900);
    assert_eq!(doc["features"]["inject_min_score"], 1.1);
    assert_eq!(doc["features"]["allow_dm_in_groups"], true);
    assert_eq!(doc["curator"]["mode"], "async");
    assert_eq!(doc["curator"]["base_url"], "https://curator.example.com/v1");
    assert_eq!(doc["curator"]["model"], "gpt-4.1-nano");
    assert_eq!(doc["curator"]["api_key_set"], true);
    assert_eq!(doc["curator"]["timeout_ms"], 5000);
    assert_eq!(doc["curator"]["max_items"], 2);
    assert_eq!(doc["curator"]["max_tokens"], 300);
    assert_eq!(doc["curator"]["ttl_secs"], 120);
    assert_eq!(doc["curator"]["min_interval_ms"], 0);
    assert_eq!(doc["curator"]["candidate_limit"], 20);

    let env_secret = "sk-env-curator-secret-777";
    sys.env
        .insert("SUPERALIGNED_CURATOR_MODE".to_owned(), "off".to_owned());
    sys.env.insert(
        "SUPERALIGNED_MID_TURN_INJECTION".to_owned(),
        "true".to_owned(),
    );
    sys.env
        .insert("SUPERALIGNED_SESSION_DEDUP".to_owned(), "true".to_owned());
    sys.env.insert(
        "SUPERALIGNED_STRICT_WORKSPACE".to_owned(),
        "true".to_owned(),
    );
    sys.env
        .insert("SUPERALIGNED_MIN_RELEVANCE".to_owned(), "0.65".to_owned());
    sys.env
        .insert("SUPERALIGNED_INJECT_MAX_ITEMS".to_owned(), "9".to_owned());
    sys.env.insert(
        "SUPERALIGNED_INJECT_MAX_TOKENS".to_owned(),
        "1200".to_owned(),
    );
    sys.env
        .insert("SUPERALIGNED_INJECT_MIN_SCORE".to_owned(), "0.0".to_owned());
    sys.env.insert(
        "SUPERALIGNED_CURATOR_BASE_URL".to_owned(),
        "https://env-curator.example.com/v1".to_owned(),
    );
    sys.env.insert(
        "SUPERALIGNED_CURATOR_MODEL".to_owned(),
        "env-model".to_owned(),
    );
    sys.env.insert(
        "SUPERALIGNED_CURATOR_API_KEY".to_owned(),
        env_secret.to_owned(),
    );

    let via_dispatch = dispatch::main_fn(
        &strs(&["config", "--worker-config", &custom_str, "--json"]),
        &sys,
    )
    .await;
    assert_eq!(via_dispatch.exit_code, 0, "{:?}", via_dispatch.err);
    let env_text = via_dispatch.out.join("\n");
    assert!(!env_text.contains(env_secret), "{env_text}");
    assert!(!env_text.contains(llm_secret), "{env_text}");
    assert!(!env_text.contains(curator_secret), "{env_text}");
    let env_doc: Value = serde_json::from_str(&env_text).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(env_doc["features"]["curator"], "off");
    assert_eq!(env_doc["features"]["mid_turn_injection"], true);
    assert_eq!(env_doc["features"]["session_dedup"], true);
    assert_eq!(env_doc["features"]["strict_workspace"], true);
    assert_eq!(env_doc["features"]["min_relevance"], 0.65);
    assert_eq!(env_doc["features"]["inject_max_items"], 9);
    assert_eq!(env_doc["features"]["inject_max_tokens"], 1200);
    assert_eq!(env_doc["features"]["inject_min_score"], 0.0);
    assert_eq!(
        env_doc["curator"]["base_url"],
        "https://env-curator.example.com/v1"
    );
    assert_eq!(env_doc["curator"]["model"], "env-model");
    assert_eq!(env_doc["curator"]["api_key_set"], true);

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn config_global_flag_leaves_superaligned_toml_untouched_and_refuses_server_config_as_worker_config()
 {
    let mut sys = temp_sys("superaligned-guard");
    let superaligned_path = Path::new(&sys.home).join("config.toml");
    let superaligned_original = "listen_address = \"127.0.0.1\"\nlisten_port = 9876\ndatabase_url = \"postgres://u@127.0.0.1:5432/superaligned\"\n";
    std::fs::write(&superaligned_path, superaligned_original).unwrap_or_else(|e| panic!("{e}"));
    let superaligned_str = superaligned_path.to_string_lossy().into_owned();

    let via_global = dispatch::main_fn(
        &strs(&[
            "--config",
            &superaligned_str,
            "config",
            "set",
            "min-relevance",
            "0.55",
        ]),
        &sys,
    )
    .await;
    assert_eq!(via_global.exit_code, 0, "{:?}", via_global.err);
    assert_eq!(
        std::fs::read_to_string(&superaligned_path).unwrap_or_default(),
        superaligned_original
    );
    let worker_path = worker_config_path(&sys.home);
    assert!(worker_path.exists());
    let worker_parsed =
        parse_strict_worker_toml(&std::fs::read_to_string(&worker_path).unwrap_or_default());
    assert_eq!(
        worker_parsed.server_url.as_deref(),
        Some("http://127.0.0.1:9876")
    );
    assert_eq!(worker_parsed.min_relevance, Some(0.55));

    let refused_show = dispatch::main_fn(
        &strs(&["config", "show", "--worker-config", &superaligned_str]),
        &sys,
    )
    .await;
    assert_eq!(refused_show.exit_code, 1);
    assert!(
        refused_show.err.join("\n").contains("config.toml"),
        "{:?}",
        refused_show.err
    );

    let refused_set = dispatch::main_fn(
        &strs(&[
            "config",
            "set",
            "min-relevance",
            "0.4",
            &format!("--worker-config={superaligned_str}"),
        ]),
        &sys,
    )
    .await;
    assert_eq!(refused_set.exit_code, 1);
    assert_eq!(
        std::fs::read_to_string(&superaligned_path).unwrap_or_default(),
        superaligned_original
    );

    sys.env.insert(
        "SUPERALIGNED_WORKER_CONFIG".to_owned(),
        superaligned_str.clone(),
    );
    let refused_env_show = dispatch::main_fn(&strs(&["config", "show"]), &sys).await;
    assert_eq!(refused_env_show.exit_code, 1);
    let refused_env_toggle =
        dispatch::main_fn(&strs(&["config", "disable", "mid-turn"]), &sys).await;
    assert_eq!(refused_env_toggle.exit_code, 1);
    assert_eq!(
        std::fs::read_to_string(&superaligned_path).unwrap_or_default(),
        superaligned_original
    );

    let missing_path = dispatch::main_fn(&strs(&["config", "--worker-config"]), &sys).await;
    assert_eq!(missing_path.exit_code, 1);
    assert!(
        missing_path
            .err
            .join("\n")
            .contains("--worker-config requires a path"),
        "{:?}",
        missing_path.err
    );

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn config_url_credentials_never_leak_in_errors_or_show_outputs() {
    let sys = temp_sys("url-creds");
    let sa_dir = Path::new(&sys.home).join(".superaligned");
    std::fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
    let cfg_path = sa_dir.join("worker.toml");
    let cfg_str = cfg_path.to_string_lossy().into_owned();

    let ftp_secret = "secret_ftp_cred_99";
    let bad_ftp = run_config_with_restart(
        &with_worker_cfg(
            &cfg_str,
            &[
                "set",
                "curator.base-url",
                &format!("ftp://user:{ftp_secret}@example.com/v1"),
            ],
        ),
        None,
        &sys,
        &noop_restart,
    )
    .await;
    assert_eq!(bad_ftp.exit_code, 1);
    let ftp_combined = format!("{}\n{}", bad_ftp.out.join("\n"), bad_ftp.err.join("\n"));
    assert!(!ftp_combined.contains(ftp_secret), "{ftp_combined}");

    let port_secret = "secret_port_cred_99";
    let bad_port = run_config_with_restart(
        &with_worker_cfg(
            &cfg_str,
            &[
                "set",
                "curator.base-url",
                &format!("https://user:{port_secret}@:99999/v1"),
            ],
        ),
        None,
        &sys,
        &noop_restart,
    )
    .await;
    assert_eq!(bad_port.exit_code, 1);
    let port_combined = format!("{}\n{}", bad_port.out.join("\n"), bad_port.err.join("\n"));
    assert!(!port_combined.contains(port_secret), "{port_combined}");

    let llm_url_secret = "secret_llm_url_99";
    std::fs::write(
        &cfg_path,
        format!(
            "server_url = \"http://127.0.0.1:1\"\naclp_port = 1\nprovider = \"openai\"\nllm_base_url = \"https://user:{llm_url_secret}@api.example.com/v1\"\nllm_model = \"gpt-4.1-mini\"\n"
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let show = run_config_with_restart(&strs(&["show", "--all"]), None, &sys, &noop_restart).await;
    assert_eq!(show.exit_code, 0, "{:?}", show.err);
    let show_text = show.out.join("\n");
    assert!(!show_text.contains(llm_url_secret), "{show_text}");
    assert!(
        show_text.contains("https://api.example.com/v1"),
        "{show_text}"
    );

    let show_json =
        run_config_with_restart(&strs(&["show", "--json"]), None, &sys, &noop_restart).await;
    assert_eq!(show_json.exit_code, 0, "{:?}", show_json.err);
    let show_json_text = show_json.out.join("\n");
    assert!(!show_json_text.contains(llm_url_secret), "{show_json_text}");
    let doc: Value = serde_json::from_str(&show_json_text).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(doc["curator"]["base_url"], "https://api.example.com/v1");
    assert_eq!(doc["curator"]["mode"], "off");

    let wk_status = run_worker(&strs(&["status", "--json"]), None, &sys).await;
    assert_eq!(wk_status.exit_code, 0, "{:?}", wk_status.err);
    let wk_text = wk_status.out.join("\n");
    assert!(!wk_text.contains(llm_url_secret), "{wk_text}");
    let wk_doc: Value = serde_json::from_str(&wk_text).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(wk_doc["curator"]["base_url"], "https://api.example.com/v1");

    let unparsable_secret = "secret_unparsable_99";
    std::fs::write(
        &cfg_path,
        format!(
            "server_url = \"http://127.0.0.1:1\"\naclp_port = 1\n\n[curator]\nbase_url = \"https://user:{unparsable_secret}@:99999/v1\"\n"
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let bad_show =
        run_config_with_restart(&strs(&["show", "--json"]), None, &sys, &noop_restart).await;
    assert_eq!(bad_show.exit_code, 0, "{:?}", bad_show.err);
    assert!(
        !bad_show.out.join("\n").contains(unparsable_secret),
        "{:?}",
        bad_show.out
    );

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn config_enable_and_disable_cover_all_features_aliases_and_curator_guard() {
    let sys = temp_sys("toggle");
    let cfg_path = Path::new(&sys.home)
        .join(".superaligned")
        .join("worker.toml");
    let cfg_str = cfg_path.to_string_lossy().into_owned();

    let blocked = run_config_with_restart(
        &with_worker_cfg(&cfg_str, &["enable", "curator"]),
        None,
        &sys,
        &noop_restart,
    )
    .await;
    assert_eq!(blocked.exit_code, 1);
    let err_text = blocked.err.join("\n");
    assert!(
        err_text.contains(
            "superaligned config set curator.base-url <url> && superaligned config set curator.model <model>"
        ),
        "{err_text}"
    );
    assert!(!cfg_path.exists());

    std::fs::create_dir_all(cfg_path.parent().unwrap_or_else(|| Path::new(&sys.home)))
        .unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(
        &cfg_path,
        "server_url = \"http://127.0.0.1:8787\"\naclp_port = 1\nprovider = \"claude-code\"\nllm_model = \"claude-sonnet\"\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let harness_blocked = run_config_with_restart(
        &with_worker_cfg(&cfg_str, &["enable", "async-curator"]),
        None,
        &sys,
        &noop_restart,
    )
    .await;
    assert_eq!(harness_blocked.exit_code, 1);

    std::fs::write(
        &cfg_path,
        "server_url = \"http://127.0.0.1:8787\"\naclp_port = 1\nprovider = \"openai\"\nllm_base_url = \"https://api.openai.com/v1\"\nllm_model = \"gpt-4.1-mini\"\n\n[curator]\nmode = \"off\"\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let inherited_ok = run_config_with_restart(
        &with_worker_cfg(&cfg_str, &["enable", "ASYNC-CURATOR"]),
        None,
        &sys,
        &noop_restart,
    )
    .await;
    assert_eq!(inherited_ok.exit_code, 0, "{:?}", inherited_ok.err);
    let parsed = parse_strict_worker_toml(&std::fs::read_to_string(&cfg_path).unwrap_or_default());
    assert_eq!(parsed.curator.mode.as_deref(), Some("async"));

    let curator_off = run_config_with_restart(
        &with_worker_cfg(&cfg_str, &["disable", "curator"]),
        None,
        &sys,
        &noop_restart,
    )
    .await;
    assert_eq!(curator_off.exit_code, 0, "{:?}", curator_off.err);
    let parsed = parse_strict_worker_toml(&std::fs::read_to_string(&cfg_path).unwrap_or_default());
    assert_eq!(parsed.curator.mode.as_deref(), Some("off"));

    for (disable_alias, enable_alias) in [
        ("mid-turn", "mid-turn-injection"),
        ("dedup", "session-dedup"),
        ("strict-workspace", "workspace-scoping"),
        ("dm-in-groups", "allow-dm-in-groups"),
    ] {
        let off = run_config_with_restart(
            &with_worker_cfg(&cfg_str, &["disable", disable_alias]),
            None,
            &sys,
            &noop_restart,
        )
        .await;
        assert_eq!(off.exit_code, 0, "{disable_alias}: {:?}", off.err);

        let on = run_config_with_restart(
            &with_worker_cfg(&cfg_str, &["enable", enable_alias]),
            None,
            &sys,
            &noop_restart,
        )
        .await;
        assert_eq!(on.exit_code, 0, "{enable_alias}: {:?}", on.err);
    }
    let parsed = parse_strict_worker_toml(&std::fs::read_to_string(&cfg_path).unwrap_or_default());
    assert_eq!(parsed.mid_turn_injection, Some(true));
    assert_eq!(parsed.session_dedup, Some(true));
    assert_eq!(parsed.strict_workspace, Some(true));
    assert_eq!(parsed.allow_dm_in_groups, Some(true));

    let rel_off = run_config_with_restart(
        &with_worker_cfg(&cfg_str, &["disable", "relevance-threshold"]),
        None,
        &sys,
        &noop_restart,
    )
    .await;
    assert_eq!(rel_off.exit_code, 0, "{:?}", rel_off.err);
    let parsed = parse_strict_worker_toml(&std::fs::read_to_string(&cfg_path).unwrap_or_default());
    assert_eq!(parsed.min_relevance, Some(0.0));

    let rel_on = run_config_with_restart(
        &with_worker_cfg(&cfg_str, &["enable", "min-relevance"]),
        None,
        &sys,
        &noop_restart,
    )
    .await;
    assert_eq!(rel_on.exit_code, 0, "{:?}", rel_on.err);
    let parsed = parse_strict_worker_toml(&std::fs::read_to_string(&cfg_path).unwrap_or_default());
    assert_eq!(parsed.min_relevance, None);

    let set_custom = run_config_with_restart(
        &with_worker_cfg(&cfg_str, &["set", "min-relevance", "0.55"]),
        None,
        &sys,
        &noop_restart,
    )
    .await;
    assert_eq!(set_custom.exit_code, 0, "{:?}", set_custom.err);
    let keep_custom = run_config_with_restart(
        &with_worker_cfg(&cfg_str, &["enable", "relevance-threshold"]),
        None,
        &sys,
        &noop_restart,
    )
    .await;
    assert_eq!(keep_custom.exit_code, 0, "{:?}", keep_custom.err);
    let parsed = parse_strict_worker_toml(&std::fs::read_to_string(&cfg_path).unwrap_or_default());
    assert_eq!(parsed.min_relevance, Some(0.55));

    let unknown = run_config_with_restart(
        &with_worker_cfg(&cfg_str, &["enable", "nope"]),
        None,
        &sys,
        &noop_restart,
    )
    .await;
    assert_eq!(unknown.exit_code, 1);

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn config_enable_relevance_threshold_sanitizes_out_of_range_and_corrupt_values() {
    let sys = temp_sys("rel-sanitize");
    let cfg_path = Path::new(&sys.home).join("worker.toml");
    let cfg_str = cfg_path.to_string_lossy().into_owned();

    for bad_line in [
        "min_relevance = 1.5",
        "min_relevance = -0.25",
        "min_relevance = \"bad\"",
    ] {
        std::fs::write(
            &cfg_path,
            format!("server_url = \"http://127.0.0.1:8787\"\naclp_port = 1\n{bad_line}\n"),
        )
        .unwrap_or_else(|e| panic!("{e}"));
        let res = run_config_with_restart(
            &with_worker_cfg(&cfg_str, &["enable", "relevance-threshold"]),
            None,
            &sys,
            &noop_restart,
        )
        .await;
        assert_eq!(res.exit_code, 0, "{bad_line}: {:?}", res.err);
        assert!(
            res.out.join("\n").contains("restored default 0.42"),
            "{bad_line}: {:?}",
            res.out
        );
        let parsed =
            parse_strict_worker_toml(&std::fs::read_to_string(&cfg_path).unwrap_or_default());
        assert_eq!(parsed.min_relevance, None, "{bad_line}");
    }

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn config_set_and_reset_validate_inputs_redact_keys_and_preserve_all_tables() {
    let sys = temp_sys("set-reset");
    let cfg_path = Path::new(&sys.home).join("worker.toml");
    let cfg_str = cfg_path.to_string_lossy().into_owned();

    std::fs::write(
        &cfg_path,
        "server_url = \"http://127.0.0.1:9999\"\ntoken = \"srv-tok\"\naclp_port = 1\naclp_token = \"aclp-tok\"\nprovider = \"claude-code\"\ndefault_graph = \"default\"\n\n[workspaces]\n\"/tmp/repo\" = \"coding\"\n\n[agent_graphs]\n\"main\" = \"personal\"\n\n[graphs.coding]\ninstructions = \"focus on architecture\"\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let curator_mode_before_url = run_config_with_restart(
        &with_worker_cfg(&cfg_str, &["set", "curator.mode", "async"]),
        None,
        &sys,
        &noop_restart,
    )
    .await;
    assert_eq!(curator_mode_before_url.exit_code, 1);

    let secret_key = "sk-never-echo-this-key-42";
    let valid_sets = [
        ("min-relevance", "0.52"),
        ("inject_max_items", "7"),
        ("inject-max-tokens", "850"),
        ("inject-min-score", "1.15"),
        ("strict_workspace", "off"),
        ("mid-turn", "false"),
        ("session_dedup", "0"),
        ("dm-in-groups", "on"),
        ("default_graph", "coding"),
        ("curator.base-url", "https://openrouter.ai/api/v1"),
        ("curator.model", "openai/gpt-4.1-mini"),
        ("curator.api_key", secret_key),
        ("curator.mode", "on"),
        ("curator.timeout_ms", "6500"),
        ("curator.max-items", "4"),
        ("curator.max_tokens", "500"),
        ("curator.ttl-secs", "240"),
        ("curator.min_interval_ms", "0"),
        ("curator.candidate-limit", "24"),
    ];

    for (key, val) in valid_sets {
        let res = run_config_with_restart(
            &with_worker_cfg(&cfg_str, &["set", key, val]),
            None,
            &sys,
            &noop_restart,
        )
        .await;
        assert_eq!(res.exit_code, 0, "{key}={val}: {:?}", res.err);
        let combined = format!("{}\n{}", res.out.join("\n"), res.err.join("\n"));
        assert!(!combined.contains(secret_key), "{key}: leaked secret");
    }

    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let mode = std::fs::metadata(&cfg_path)
            .unwrap_or_else(|e| panic!("{e}"))
            .permissions()
            .mode()
            & 0o777;
        assert_eq!(mode, 0o600);
    }

    let raw = std::fs::read_to_string(&cfg_path).unwrap_or_default();
    let parsed = parse_strict_worker_toml(&raw);
    assert_eq!(parsed.server_url.as_deref(), Some("http://127.0.0.1:9999"));
    assert_eq!(parsed.token.as_deref(), Some("srv-tok"));
    assert_eq!(parsed.aclp_token.as_deref(), Some("aclp-tok"));
    assert_eq!(
        parsed.workspaces.get("/tmp/repo").map(String::as_str),
        Some("coding")
    );
    assert_eq!(
        parsed.agent_graphs.get("main").map(String::as_str),
        Some("personal")
    );
    assert_eq!(
        parsed
            .graphs
            .get("coding")
            .and_then(|g| g.instructions.as_deref()),
        Some("focus on architecture")
    );
    assert_eq!(parsed.min_relevance, Some(0.52));
    assert_eq!(parsed.inject_max_items, Some(7));
    assert_eq!(parsed.inject_max_tokens, Some(850));
    assert_eq!(parsed.inject_min_score, Some(1.15));
    assert_eq!(parsed.strict_workspace, Some(false));
    assert_eq!(parsed.mid_turn_injection, Some(false));
    assert_eq!(parsed.session_dedup, Some(false));
    assert_eq!(parsed.allow_dm_in_groups, Some(true));
    assert_eq!(parsed.default_graph.as_deref(), Some("coding"));
    assert_eq!(parsed.curator.mode.as_deref(), Some("async"));
    assert_eq!(
        parsed.curator.base_url.as_deref(),
        Some("https://openrouter.ai/api/v1")
    );
    assert_eq!(parsed.curator.model.as_deref(), Some("openai/gpt-4.1-mini"));
    assert_eq!(parsed.curator.api_key.as_deref(), Some(secret_key));
    assert_eq!(parsed.curator.timeout_ms, Some(6500));
    assert_eq!(parsed.curator.max_items, Some(4));
    assert_eq!(parsed.curator.max_tokens, Some(500));
    assert_eq!(parsed.curator.ttl_secs, Some(240));
    assert_eq!(parsed.curator.min_interval_ms, Some(0));
    assert_eq!(parsed.curator.candidate_limit, Some(24));

    let invalid_sets = [
        ("min-relevance", "-0.1"),
        ("min-relevance", "1.1"),
        ("min-relevance", "NaN"),
        ("min-relevance", "inf"),
        ("inject-max-items", "0"),
        ("inject-max-tokens", "0"),
        ("inject-min-score", "-0.1"),
        ("inject-min-score", "NaN"),
        ("inject-min-score", "inf"),
        ("strict-workspace", "maybe"),
        ("default-graph", "Bad-Name"),
        ("curator.mode", "invalid"),
        ("curator.base-url", "ftp://example.com/v1"),
        ("curator.base-url", "not-a-url"),
        ("curator.base-url", "https://user:secretpwd@example.com/v1"),
        ("curator.base-url", "https://example.com/v1#frag"),
        ("curator.model", "   "),
        ("curator.api-key", "   "),
        ("curator.timeout-ms", "0"),
        ("curator.max-items", "0"),
        ("curator.max-tokens", "0"),
        ("curator.ttl-secs", "0"),
        ("curator.min-interval-ms", "-5"),
        ("curator.candidate-limit", "0"),
        ("unknown.key", "1"),
    ];
    for (key, val) in invalid_sets {
        let res = run_config_with_restart(
            &with_worker_cfg(&cfg_str, &["set", key, val]),
            None,
            &sys,
            &noop_restart,
        )
        .await;
        assert_eq!(res.exit_code, 1, "expected failure for {key}={val}");
        assert!(
            !res.err.join("\n").contains("secretpwd"),
            "error must not echo embedded URL credentials"
        );
    }

    let warn_reset = run_config_with_restart(
        &with_worker_cfg(&cfg_str, &["reset", "curator.model"]),
        None,
        &sys,
        &noop_restart,
    )
    .await;
    assert_eq!(warn_reset.exit_code, 0, "{:?}", warn_reset.err);
    assert!(
        warn_reset.out.join("\n").contains("warning:"),
        "{:?}",
        warn_reset.out
    );

    for key in [
        "min-relevance",
        "inject-max-items",
        "inject-max-tokens",
        "strict-workspace",
        "mid-turn-injection",
        "session-dedup",
        "allow-dm-in-groups",
        "default-graph",
        "curator.mode",
        "curator.base-url",
        "curator.api-key",
        "curator.timeout-ms",
        "curator.max-items",
        "curator.max-tokens",
        "curator.ttl-secs",
        "curator.min-interval-ms",
        "curator.candidate-limit",
    ] {
        let res = run_config_with_restart(
            &with_worker_cfg(&cfg_str, &["reset", key]),
            None,
            &sys,
            &noop_restart,
        )
        .await;
        assert_eq!(res.exit_code, 0, "reset {key}: {:?}", res.err);
    }

    let after_reset = std::fs::read_to_string(&cfg_path).unwrap_or_default();
    assert!(!after_reset.contains("[curator]"), "{after_reset}");
    let parsed_after = parse_strict_worker_toml(&after_reset);
    assert_eq!(parsed_after.min_relevance, None);
    assert_eq!(parsed_after.default_graph, None);
    assert_eq!(
        parsed_after.workspaces.get("/tmp/repo").map(String::as_str),
        Some("coding")
    );
    assert_eq!(
        parsed_after.agent_graphs.get("main").map(String::as_str),
        Some("personal")
    );
    assert_eq!(
        parsed_after
            .graphs
            .get("coding")
            .and_then(|g| g.instructions.as_deref()),
        Some("focus on architecture")
    );

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn config_restart_flag_invokes_restart_helper_and_surfaces_failures() {
    let sys = temp_sys("restart");
    let cfg_path = Path::new(&sys.home).join("worker.toml");
    let cfg_str = cfg_path.to_string_lossy().into_owned();

    let calls = Arc::new(AtomicUsize::new(0));
    let calls_ok = Arc::clone(&calls);
    let ok_hook = move |_s: &Sys| -> Result<(), String> {
        calls_ok.fetch_add(1, Ordering::SeqCst);
        Ok(())
    };

    let no_restart = run_config_with_restart(
        &with_worker_cfg(&cfg_str, &["disable", "mid-turn"]),
        None,
        &sys,
        &ok_hook,
    )
    .await;
    assert_eq!(no_restart.exit_code, 0, "{:?}", no_restart.err);
    assert_eq!(calls.load(Ordering::SeqCst), 0);
    assert!(
        no_restart
            .out
            .join("\n")
            .contains("next: run superaligned start --again to apply changes"),
        "{:?}",
        no_restart.out
    );

    let with_restart = run_config_with_restart(
        &with_worker_cfg(&cfg_str, &["enable", "mid-turn", "--restart"]),
        None,
        &sys,
        &ok_hook,
    )
    .await;
    assert_eq!(with_restart.exit_code, 0, "{:?}", with_restart.err);
    assert_eq!(calls.load(Ordering::SeqCst), 1);
    assert!(
        with_restart
            .out
            .join("\n")
            .contains("restarted worker service"),
        "{:?}",
        with_restart.out
    );

    let fail_hook =
        |_s: &Sys| -> Result<(), String> { Err("worker service not loaded".to_owned()) };
    let failed_restart = run_config_with_restart(
        &with_worker_cfg(&cfg_str, &["set", "inject-max-items", "5", "--restart"]),
        None,
        &sys,
        &fail_hook,
    )
    .await;
    assert_eq!(failed_restart.exit_code, 1);
    assert!(
        failed_restart
            .err
            .join("\n")
            .contains("worker service not loaded"),
        "{:?}",
        failed_restart.err
    );
    let parsed = parse_strict_worker_toml(&std::fs::read_to_string(&cfg_path).unwrap_or_default());
    assert_eq!(parsed.inject_max_items, Some(5));

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn config_toggles_embeddings_and_async_learning_across_server_and_worker_configs() {
    let sys = temp_sys("emb-learn");
    let server_cfg = PathBuf::from(&sys.home).join("config.toml");
    let server_cfg_str = server_cfg.to_string_lossy().into_owned();
    let worker_cfg = PathBuf::from(&sys.home).join("worker.toml");
    let worker_cfg_str = worker_cfg.to_string_lossy().into_owned();
    let init = dispatch::main_fn(
        &strs(&[
            "--config",
            &server_cfg_str,
            "init",
            "--database-url",
            "postgres://u@127.0.0.1:5432/superaligned",
        ]),
        &sys,
    )
    .await;
    assert_eq!(init.exit_code, 0, "{:?}", init.err);

    let emb_on = dispatch::main_fn(
        &strs(&[
            "--config",
            &server_cfg_str,
            "config",
            "enable",
            "embeddings",
        ]),
        &sys,
    )
    .await;
    assert_eq!(emb_on.exit_code, 0, "{:?}", emb_on.err);
    let loaded =
        superaligned_engine::service::config::load_config_file(&server_cfg_str, &Env::new(), false)
            .unwrap_or_else(|e| panic!("{e}"));
    assert!(loaded.embeddings.enabled);
    assert_eq!(
        loaded.embeddings.mode,
        superaligned_engine::service::config::EmbeddingMode::Ollama
    );

    let set_cos = dispatch::main_fn(
        &strs(&[
            "--config",
            &server_cfg_str,
            "config",
            "set",
            "embeddings.min-cosine",
            "0.44",
        ]),
        &sys,
    )
    .await;
    assert_eq!(set_cos.exit_code, 0, "{:?}", set_cos.err);
    let loaded2 =
        superaligned_engine::service::config::load_config_file(&server_cfg_str, &Env::new(), false)
            .unwrap_or_else(|e| panic!("{e}"));
    assert!((loaded2.embeddings.min_cosine - 0.44).abs() < 1e-9);
    assert!((loaded2.learning.dormancy_days_code - 28.0).abs() < 1e-9);

    for (val, code) in [("0", 0), ("-1", 1)] {
        let set_code = dispatch::main_fn(
            &strs(&[
                "--config",
                &server_cfg_str,
                "config",
                "set",
                "learning.dormancy-days-code",
                val,
            ]),
            &sys,
        )
        .await;
        assert_eq!(set_code.exit_code, code, "{:?}", set_code.err);
    }
    let loaded_code =
        superaligned_engine::service::config::load_config_file(&server_cfg_str, &Env::new(), false)
            .unwrap_or_else(|e| panic!("{e}"));
    assert!(loaded_code.learning.dormancy_days_code.abs() < 1e-9);

    let learn_off = dispatch::main_fn(
        &strs(&[
            "--config",
            &server_cfg_str,
            "config",
            "disable",
            "learning",
            "--worker-config",
            &worker_cfg_str,
        ]),
        &sys,
    )
    .await;
    assert_eq!(learn_off.exit_code, 0, "{:?}", learn_off.err);
    let parsed_w =
        parse_strict_worker_toml(&std::fs::read_to_string(&worker_cfg).unwrap_or_default());
    assert_eq!(parsed_w.learning.enabled, Some(false));
    let loaded3 =
        superaligned_engine::service::config::load_config_file(&server_cfg_str, &Env::new(), false)
            .unwrap_or_else(|e| panic!("{e}"));
    assert!(!loaded3.learning.enabled);

    let show = dispatch::main_fn(
        &strs(&[
            "--config",
            &server_cfg_str,
            "config",
            "show",
            "--json",
            "--worker-config",
            &worker_cfg_str,
        ]),
        &sys,
    )
    .await;
    assert_eq!(show.exit_code, 0, "{:?}", show.err);
    let payload: Value =
        serde_json::from_str(&show.out.join("\n")).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(payload["embeddings"]["enabled"], true);
    assert_eq!(payload["learning"]["enabled"], false);
    assert_eq!(payload["features"]["session_instructions"], true);

    let orient_off = dispatch::main_fn(
        &strs(&[
            "--config",
            &server_cfg_str,
            "config",
            "disable",
            "session-instructions",
            "--worker-config",
            &worker_cfg_str,
        ]),
        &sys,
    )
    .await;
    assert_eq!(orient_off.exit_code, 0, "{:?}", orient_off.err);
    let parsed_orient =
        parse_strict_worker_toml(&std::fs::read_to_string(&worker_cfg).unwrap_or_default());
    assert_eq!(parsed_orient.session_instructions, Some(false));
    assert_eq!(parsed_orient.session_rules, None);

    for (verb, is_on) in [("disable", false), ("enable", true)] {
        let said = dispatch::main_fn(
            &strs(&[
                "--config",
                &server_cfg_str,
                "config",
                verb,
                "session-rules",
                "--worker-config",
                &worker_cfg_str,
            ]),
            &sys,
        )
        .await;
        assert_eq!(said.exit_code, 0, "{:?}", said.err);
        let saved =
            parse_strict_worker_toml(&std::fs::read_to_string(&worker_cfg).unwrap_or_default());
        assert_eq!(saved.session_rules, Some(is_on));
    }

    let _ = std::fs::remove_dir_all(&sys.home);
}

#[tokio::test]
async fn show_lists_every_setting_and_every_name_works_old_and_new() {
    let sys = temp_sys("names");
    let dir = std::path::Path::new(&sys.home).join(".superaligned");
    std::fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
    std::fs::write(dir.join("config.toml"), "").unwrap_or_else(|e| panic!("{e}"));
    let show = run_config_with_restart(&[], None, &sys, &noop_restart).await;
    let settings: Vec<&str> = show
        .out
        .iter()
        .filter_map(|l| l.strip_prefix("  ")?.split_whitespace().next())
        .collect();
    assert_eq!(
        settings,
        [
            "helper-model",
            "during-work",
            "session-instructions",
            "session-rules",
            "no-repeats",
            "this-project-only",
            "match-strength",
            "inject-max-items",
            "default-graph",
            "embeddings",
            "learning"
        ]
    );
    for (new, old) in [
        ("during-work", "mid-turn"),
        ("no-repeats", "dedup"),
        ("this-project-only", "strict-workspace"),
        ("match-strength", "relevance-threshold"),
        ("learning-confirm", "learning-corroboration"),
        ("learning-tidy", "learning-consolidation"),
        ("learning-fade", "learning-decay"),
        ("helper-model", "curator"),
    ] {
        let mut said = Vec::new();
        for name in [new, old] {
            let args = strs(&["disable", name]);
            let res = run_config_with_restart(&args, None, &sys, &noop_restart).await;
            assert_eq!(res.exit_code, 0, "{name}: {:?}", res.err);
            said.push(res.out);
        }
        assert_eq!(said[0], said[1], "{new}");
        assert!(said[0].join("\n").contains(new), "{:?}", said[0]);
    }
    let _ = std::fs::remove_dir_all(&sys.home);
}
