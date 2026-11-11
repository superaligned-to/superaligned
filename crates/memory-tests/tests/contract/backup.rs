//! `memory backup`: a snapshot restores into every driver with the digest it
//! was taken with, holds only allow-listed store content, and no secret
//! leaves the install inside one.

#![recursion_limit = "256"]

use std::collections::BTreeSet;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use memory_cli::commands::backup::bundle::{RestoreOpts, create_from, manifest, restore_into};
use memory_cli::commands::migrate_store::side::Side;
use memory_cli::commands::migrate_store::units::{Opts, copy, preflight};
use memory_cli::commands::migrate_store::verify::{Digest, compare, digest};
use memory_cli::sys::Sys;
use memory_cli::tree;
use memory_core::js_json::JsonValue;
use memory_service::config::{Config, parse_config};
use memory_service::env_compat::Env;
use memory_service::ingest_log::sweep_logs;
use memory_service::settings::SECRET_KEYS;
use memory_store::backup::{BackupSink as _, FsSink, SharedSink};
use memory_store::sqlite::DEFAULT_FILE;
use memory_tests::conformance::write_in;
use memory_tests::temp_dir;

const SIDECAR: &str = concat!(
    r#"{"version":2,"space":{"id":"m3@3","model":"m3","dimensions":3}}"#,
    "\n",
    r#"{"hash":"h1","id":"a1","v":[0.1,0.2,0.3]}"#,
    "\n"
);
const T0: f64 = 1_780_000_000_000.0;

fn put(root: &Path, rel: &str, body: &str) {
    let p = root.join(rel);
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    std::fs::write(&p, body).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
}

fn secret(k: &str) -> String {
    format!("FAKE-SECRET-{k}-7f3a")
}

/// Every secret settings key at the top and nested, a token store, and an
/// `llmBaseUrl` the restore tests follow.
fn as_toml(json: &str) -> String {
    memory_core::toml_json::to_string(&JsonValue::from_json_str(json).unwrap_or(JsonValue::Null))
}

fn settings_with_secrets() -> String {
    let mut top: Vec<(String, JsonValue)> = SECRET_KEYS
        .iter()
        .map(|k| ((*k).to_owned(), JsonValue::String(secret(k))))
        .collect();
    top.push((
        "llm_base_url".to_owned(),
        JsonValue::String("https://llm.source.example/v1".to_owned()),
    ));
    top.push((
        "model_fast".to_owned(),
        JsonValue::String("m-fast".to_owned()),
    ));
    top.push((
        "credentialIndex".to_owned(),
        JsonValue::Object(vec![(
            "x".to_owned(),
            JsonValue::String(secret("credentialIndex")),
        )]),
    ));
    JsonValue::Object(top).to_json_string()
}

async fn fixture(data: &Path, secrets: bool) {
    for (id, ns) in [("a1", "team"), ("a2", "team"), ("b1", "ops")] {
        tree::write_memory(data, &write_in(id, ns)).unwrap_or_else(|e| panic!("{e}"));
    }
    let queue: String = (0..20)
        .map(|i| format!("{{\"observationId\":\"o{i}\",\"text\":\"line {i}\"}}\n"))
        .collect();
    put(data, "team/ingest-log.jsonl", &queue);
    put(
        data,
        "team/aliases.jsonl",
        "{\"from\":\"a0\",\"to\":\"a1\"}\n",
    );
    put(data, "team/vectors.jsonl", SIDECAR);
    if secrets {
        put(
            data,
            "state/settings.toml",
            &as_toml(&settings_with_secrets()),
        );
        put(
            data,
            "state/tokens.json",
            &format!("{{\"tokens\":[{{\"secret\":\"{}\"}}]}}", secret("tokens")),
        );
    } else {
        put(data, "state/settings.toml", "model_fast = \"m-fast\"\n");
    }
}

async fn into_sqlite(data: &Path, extra: &[(&str, &str)]) {
    let src = Side::tree(data);
    let dst = Side::sqlite(&data.join(DEFAULT_FILE)).unwrap_or_else(|e| panic!("{e}"));
    preflight(&src, &dst, false)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    copy(&src, &dst, Opts::default())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    for (k, body) in extra {
        dst.write(k, body).await.unwrap_or_else(|e| panic!("{e}"));
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map_or(1, |a| a.port())
}

fn raw_config(data: &Path, driver: &str, backups: &Path) -> JsonValue {
    JsonValue::Object(vec![
        (
            "data_dir".into(),
            JsonValue::String(data.to_string_lossy().into()),
        ),
        ("storage_driver".into(), JsonValue::String(driver.into())),
        ("embedding_driver".into(), JsonValue::String("none".into())),
        (
            "listen_address".into(),
            JsonValue::String("127.0.0.1".into()),
        ),
        (
            "listen_port".into(),
            JsonValue::Number(f64::from(free_port())),
        ),
        ("default_namespace".into(), JsonValue::String("team".into())),
        (
            "namespaces".into(),
            JsonValue::Array(
                ["team", "ops"]
                    .iter()
                    .map(|n| {
                        JsonValue::Object(vec![("name".into(), JsonValue::String((*n).into()))])
                    })
                    .collect(),
            ),
        ),
        (
            "backup_driver".into(),
            JsonValue::String("filesystem".into()),
        ),
        (
            "backup_dir".into(),
            JsonValue::String(backups.to_string_lossy().into()),
        ),
    ])
}

fn config(home: &Path, name: &str, data: &Path, driver: &str, backups: &Path) -> String {
    let path = home.join(name);
    put(
        home,
        name,
        &memory_core::toml_json::to_string(&raw_config(data, driver, backups)),
    );
    use std::os::unix::fs::PermissionsExt as _;
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    path.to_string_lossy().into_owned()
}

fn parsed(root: &Path, data: &Path, backups: &Path) -> Config {
    parse_config(
        &raw_config(data, "sqlite", backups),
        &Env::new(),
        &root.to_string_lossy(),
    )
    .unwrap_or_else(|e| panic!("{e}"))
}

async fn cli(home: &Path, args: &[&str]) -> (u32, Vec<String>, Vec<String>) {
    let sys = Sys {
        home: home.to_string_lossy().into_owned(),
        cwd: home.to_string_lossy().into_owned(),
        env: Env::new(),
    };
    let argv: Vec<String> = args.iter().map(|s| (*s).to_owned()).collect();
    let r = memory_cli::dispatch::main_fn(&argv, &sys).await;
    (r.exit_code, r.out, r.err)
}

fn without_settings(d: &Digest) -> Digest {
    let mut d = d.clone();
    d.state.remove("state/tokens.json");
    d.state.remove("state/settings.toml");
    d
}

fn every_file(root: &Path) -> Vec<PathBuf> {
    let mut out = Vec::new();
    let mut stack = vec![root.to_path_buf()];
    while let Some(dir) = stack.pop() {
        for e in std::fs::read_dir(&dir).into_iter().flatten().flatten() {
            let p = e.path();
            if p.is_dir() {
                stack.push(p);
            } else {
                out.push(p);
            }
        }
    }
    out
}

fn settings_at(data: &Path) -> JsonValue {
    memory_core::toml_json::parse(
        &std::fs::read_to_string(data.join("state/settings.toml")).unwrap_or_default(),
    )
    .unwrap_or(JsonValue::Null)
}

#[tokio::test]
async fn a_backup_restores_into_sqlite_with_the_digest_it_was_taken_with() {
    let home = temp_dir("memory-backup-home-");
    let (data, backups) = (home.path().join("data"), home.path().join("backups"));
    fixture(&data, true).await;
    into_sqlite(&data, &[]).await;
    let c = config(home.path(), "memory.toml", &data, "sqlite", &backups);

    let (code, out, err) = cli(home.path(), &["backup", "now", "--config", &c]).await;
    assert_eq!(code, 0, "{err:?}");
    assert!(out.iter().any(|l| l.contains("3 memories")), "{out:?}");
    let id = out[1]
        .split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned();

    let (code, out, err) = cli(home.path(), &["backup", "list", "--config", &c]).await;
    assert_eq!(code, 0, "{err:?}");
    assert!(out[0].starts_with(&id), "{out:?}");
    let (code, _, err) = cli(home.path(), &["backup", "--config", &c, "verify", &id]).await;
    assert_eq!(code, 0, "{err:?}");
    let (code, _, err) = cli(
        home.path(),
        &["backup", "verify", "20200101T000000Z", "--config", &c],
    )
    .await;
    assert_eq!(code, 1, "{err:?}");

    let live = without_settings(
        &digest(&Side::tree(&data))
            .await
            .unwrap_or_else(|e| panic!("{e}")),
    );
    for (name, driver) in [("db.json", "sqlite")] {
        let dst = home.path().join(name.replace(".json", ""));
        let _ = std::fs::create_dir_all(&dst);
        let into = config(home.path(), name, &dst, driver, &backups);
        let (code, out, err) = cli(
            home.path(),
            &["backup", "restore", "--config", &c, &id, "--into", &into],
        )
        .await;
        assert_eq!(code, 0, "{driver}: {err:?}");
        assert!(
            out.iter().any(|l| l.contains("and verified them")),
            "{out:?}"
        );
        let side = Side::sqlite(&dst.join(DEFAULT_FILE)).unwrap_or_else(|e| panic!("{e}"));
        let got = without_settings(&digest(&side).await.unwrap_or_else(|e| panic!("{e}")));
        assert_eq!(compare(&live, &got), None, "{driver}");
        assert_eq!(
            got.totals(),
            (3, 2, 1),
            "{driver}: memories, queue + aliases, vectors"
        );

        let (code, _, err) = cli(
            home.path(),
            &["backup", "restore", &id, "--config", &c, "--into", &into],
        )
        .await;
        assert_eq!(code, 1, "a second restore into a full store is refused");
        assert!(
            err.iter().any(|l| l.contains("already holds data")),
            "{err:?}"
        );
    }
}

#[tokio::test]
async fn backups_are_off_until_configured() {
    let home = temp_dir("memory-backup-off-");
    let data = home.path().join("data");
    fixture(&data, false).await;
    let path = home.path().join("memory.toml");
    put(
        home.path(),
        "memory.toml",
        &memory_core::toml_json::to_string(&JsonValue::Object(vec![
            (
                "data_dir".into(),
                JsonValue::String(data.to_string_lossy().into()),
            ),
            ("storage_driver".into(), JsonValue::String("sqlite".into())),
        ])),
    );
    use std::os::unix::fs::PermissionsExt as _;
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    let c = path.to_string_lossy().into_owned();
    let (code, _, err) = cli(home.path(), &["backup", "now", "--config", &c]).await;
    assert_eq!(code, 1);
    assert!(err.iter().any(|l| l.contains("backups are off")), "{err:?}");
    assert!(!home.path().join("backups").exists());
}

#[tokio::test]
async fn no_secret_reaches_a_backup_or_the_queue_archive() {
    let home = temp_dir("memory-backup-secrets-");
    let (data, backups) = (home.path().join("data"), home.path().join("backups"));
    fixture(&data, true).await;
    let old = memory_core::iso_instant(T0 - 400.0 * 86_400_000.0).unwrap_or_default();
    let swept: String = (0..3)
        .map(|i| format!("{{\"at\":\"{old}\",\"stage\":\"observed\",\"observationId\":\"s{i}\",\"text\":\"old {i}\"}}\n"))
        .collect();
    put(&data, "team/ingest-log.jsonl", &swept);
    into_sqlite(
        &data,
        &[(
            "state/tokens.json",
            &format!("{{\"tokens\":[{{\"secret\":\"{}\"}}]}}", secret("tokens")),
        )],
    )
    .await;
    let db = memory_store::sqlite::open_sqlite(&data.join(DEFAULT_FILE))
        .unwrap_or_else(|e| panic!("{e}"));
    let _bound = db.bind(&data);
    let sink = FsSink::new(&backups);
    sweep_logs(&data, &["team".to_owned()], 14, 90, T0, None, Some(&sink)).await;
    assert!(
        !sink
            .list("ingest-log/")
            .await
            .unwrap_or_default()
            .is_empty()
    );

    let c = config(home.path(), "memory.toml", &data, "sqlite", &backups);
    let (code, out, err) = cli(home.path(), &["backup", "now", "--config", &c]).await;
    assert_eq!(code, 0, "{err:?}");
    assert!(
        out.iter().any(|l| l.contains("state/tokens.json")),
        "{out:?}"
    );
    let files = every_file(&backups);
    assert!(files.len() > 3, "{files:?}");
    let mut wanted: Vec<String> = SECRET_KEYS.iter().map(|k| secret(k)).collect();
    wanted.extend([secret("tokens"), secret("credentialIndex")]);
    for f in files {
        let text = String::from_utf8_lossy(&std::fs::read(&f).unwrap_or_default()).into_owned();
        for s in &wanted {
            assert!(
                !text.contains(s.as_str()),
                "{s} leaked into {}",
                f.display()
            );
        }
    }
}

#[tokio::test]
async fn only_allow_listed_files_are_bundled() {
    let root = temp_dir("memory-backup-allow-");
    let (data, backups) = (root.path().join("data"), root.path().join("backups"));
    fixture(&data, true).await;
    let allowed = [
        "state/pending/abc.json",
        "state/idempotency/abc",
        "state/costs/2026-06-01.jsonl",
        "state/corrections.jsonl",
        "state/corrections-dropped.json",
        "state/recall-feedback.jsonl",
        "state/recall-feedback-dropped.json",
        "state/idempotency.jsonl",
        "stats/feedback.json",
        "stats/team/ingest-hours/1.json",
        "team/recall-log.jsonl",
        "team/recall-log-dropped.json",
        "team/ingest-log-dropped.json",
        "team/documents.json",
    ];
    let denied = [
        "memory.toml",
        "harness.json",
        "harness.toml",
        "harness-credential.json",
        "codex/auth.json",
        "claude/.credentials.json",
        "opencode/auth.json",
        "logs/server.log",
        "state/audit.jsonl",
        "state/events.jsonl",
        "state/server.json",
        "state/tokens.json",
        "state/token-usage.json",
        "state/text-read-audit.jsonl",
        "state/text-read-budget.json",
        "state/credential-index.json",
        "state/machine-clients.json",
        "state/rule-proposals.jsonl",
        "state/rule-proposals-dropped.json",
        "state/governance/gov-1.json",
        "team/notes.txt",
        "elsewhere/documents.json",
        "memory.sqlite3",
    ];
    for k in allowed.iter().chain(denied.iter()) {
        put(&data, k, "{}\n");
    }
    tree::write_memory(&data, &write_in("c1", "elsewhere")).unwrap_or_else(|e| panic!("{e}"));
    let sink: SharedSink = Arc::new(FsSink::new(&backups));
    let cfg = parsed(root.path(), &data, &backups);
    let m = create_from(&cfg, &Side::tree(&data), None, &sink, T0)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let pre = format!("{}/store/", m.id);
    let all: Vec<&str> = m
        .parts
        .iter()
        .filter_map(|p| p.key.strip_prefix(&pre))
        .collect();
    assert!(!all.iter().any(|k| k.starts_with("elsewhere/")), "{all:?}");
    assert!(
        all.iter().any(|k| k.starts_with("ops/memories/")),
        "{all:?}"
    );
    let got: BTreeSet<&str> = all
        .into_iter()
        .filter(|k| !k.contains("/memories/"))
        .collect();
    let mut want: BTreeSet<&str> = allowed.iter().copied().collect();
    want.extend([
        "state/settings.toml",
        "team/ingest-log.jsonl",
        "team/aliases.jsonl",
        "team/vectors.jsonl",
    ]);
    assert_eq!(got, want);
    for k in denied {
        if k == "memory.sqlite3" || k == "state/server.json" || k.starts_with("logs/") {
            continue;
        }
        assert!(
            m.excluded.iter().any(|e| e == k),
            "{k} not reported: {:?}",
            m.excluded
        );
    }
}

#[tokio::test]
async fn a_restore_keeps_the_targets_endpoints_unless_asked() {
    let root = temp_dir("memory-backup-endpoints-");
    let (data, backups) = (root.path().join("data"), root.path().join("backups"));
    fixture(&data, true).await;
    let sink: SharedSink = Arc::new(FsSink::new(&backups));
    let cfg = parsed(root.path(), &data, &backups);
    let m = create_from(&cfg, &Side::tree(&data), None, &sink, T0)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    for (keep, dir) in [(false, "a"), (true, "b")] {
        let dst = root.path().join(dir);
        let _ = std::fs::create_dir_all(&dst);
        restore_into(
            &sink,
            &m,
            &Side::tree(&dst),
            &RestoreOpts {
                keep_endpoints: keep,
            },
        )
        .await
        .unwrap_or_else(|e| panic!("{e}"));
        let s = settings_at(&dst);
        assert_eq!(
            s.get("model_fast").and_then(JsonValue::as_str),
            Some("m-fast")
        );
        let url = s.get("llm_base_url").and_then(JsonValue::as_str);
        if keep {
            assert_eq!(url, Some("https://llm.source.example/v1"));
        } else {
            assert_eq!(url, None, "{s:?}");
        }
        for k in SECRET_KEYS {
            assert!(s.get(k).is_none(), "{k}");
        }
    }
}

fn database_url() -> Option<String> {
    std::env::var("MEMORY_TEST_DATABASE_URL")
        .ok()
        .filter(|u| !u.is_empty())
}

fn schema() -> String {
    static N: AtomicU64 = AtomicU64::new(0);
    let nanos = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |d| d.as_nanos());
    format!("test_{nanos:x}{:x}", N.fetch_add(1, Ordering::SeqCst))
}

#[tokio::test]
async fn a_tree_backup_restores_into_postgres_and_back() {
    let Some(url) = database_url() else {
        eprintln!("note: PostgreSQL backup lane skipped (set MEMORY_TEST_DATABASE_URL)");
        return;
    };
    let root = temp_dir("memory-backup-pg-");
    let (data, back) = (root.path().join("data"), root.path().join("back"));
    let backups = root.path().join("backups");
    fixture(&data, false).await;
    let sink: SharedSink = Arc::new(FsSink::new(&backups));
    let cfg = parsed(root.path(), &data, &backups);
    let src = Side::tree(&data);
    let keep = RestoreOpts {
        keep_endpoints: true,
    };
    let first = create_from(&cfg, &src, None, &sink, T0)
        .await
        .unwrap_or_else(|e| panic!("{e}"));

    let pg = Side::postgres("test postgres", &url, Some(&schema()))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    restore_into(&sink, &first, &pg, &keep)
        .await
        .unwrap_or_else(|e| panic!("fs -> pg: {e}"));
    let second = create_from(&cfg, &pg, None, &sink, T0 + 100_000.0)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(compare(&first.sums.digest(), &second.sums.digest()), None);

    let _ = std::fs::create_dir_all(&back);
    let fs_back = Side::tree(&back);
    let m = manifest(&sink, &second.id)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    restore_into(&sink, &m, &fs_back, &keep)
        .await
        .unwrap_or_else(|e| panic!("pg -> fs: {e}"));
    let (a, b) = (
        digest(&src).await.unwrap_or_else(|e| panic!("{e}")),
        digest(&fs_back).await.unwrap_or_else(|e| panic!("{e}")),
    );
    assert_eq!(compare(&a, &b), None);
    pg.close().await;
}

#[tokio::test]
async fn a_tampered_manifest_cannot_write_outside_the_restore() {
    let root = temp_dir("memory-backup-tamper-");
    let (data, backups) = (root.path().join("data"), root.path().join("backups"));
    fixture(&data, false).await;
    let sink: SharedSink = Arc::new(FsSink::new(&backups));
    let cfg = parsed(root.path(), &data, &backups);
    let mut m = create_from(&cfg, &Side::tree(&data), None, &sink, T0)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    if let Some(p) = m.parts.first_mut() {
        p.key = format!("{}/store/../../escaped", m.id);
    }
    let dst = root.path().join("dst");
    let _ = std::fs::create_dir_all(&dst);
    let opts = RestoreOpts {
        keep_endpoints: false,
    };
    let e = restore_into(&sink, &m, &Side::tree(&dst), &opts)
        .await
        .err()
        .unwrap_or_default();
    assert!(e.contains("invalid backup key"), "{e}");
    assert!(!root.path().join("escaped").exists());

    let mut m = manifest(&sink, &m.id)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    if let Some(p) = m.parts.first_mut() {
        p.size += 1;
    }
    let e = restore_into(&sink, &m, &Side::tree(&dst), &opts)
        .await
        .err()
        .unwrap_or_default();
    assert!(e.contains("bytes, not"), "{e}");
}
