//! `memory migrate-store`: every unit copied between drivers, verified by
//! digest, and resumable after an interruption at any write.

#![recursion_limit = "256"]

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::time::{SystemTime, UNIX_EPOCH};

use memory_cli::commands::migrate_store::side::Side;
use memory_cli::commands::migrate_store::units::{Opts, copy, preflight};
use memory_cli::commands::migrate_store::verify::{compare, digest};
use memory_cli::sys::Sys;
use memory_core::js_json::JsonValue;
use memory_service::env_compat::Env;
use memory_store::filesystem::FsStorage;
use memory_store::port::{StorageLike as _, StoreError};
use memory_store::sqlite::DEFAULT_FILE;
use memory_tests::conformance::{ok, write_in};
use memory_tests::temp_dir;
use tokio_postgres::NoTls;

const TEAM_SIDECAR: &str = concat!(
    r#"{"version":2,"space":{"id":"m3@3","model":"m3","dimensions":3}}"#,
    "\n",
    r#"{"hash":"h2","id":"a2","v":[0.25,0.5,1]}"#,
    "\n",
    r#"{"hash":"h1","id":"a1","v":[0.1,0.2,0.3]}"#,
    "\n",
    r#"{"hash":"h1","id":"a1","v":[0.001181194,-0.5,1]}"#,
    "\n"
);
const OPS_SIDECAR: &str = concat!(
    r#"{"version":2,"space":{"id":"m2@2+r1","model":"m2","dimensions":2,"revision":"r1"}}"#,
    "\n",
    r#"{"hash":"h9","id":"b1","v":[1,0]}"#,
    "\n"
);

fn put(root: &Path, rel: &str, body: &str) {
    let p = root.join(rel);
    if let Some(d) = p.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    std::fs::write(&p, body).unwrap_or_else(|e| panic!("{}: {e}", p.display()));
}

async fn fixture(data: &Path, tokens: &Path) {
    let s = FsStorage::new(data);
    for (id, ns) in [("a1", "team"), ("a2", "team"), ("b1", "ops")] {
        ok(s.write_memory(write_in(id, ns)).await, "write");
    }
    let journal: String = (0..50)
        .map(|i| format!("{{\"observationId\":\"o{i}\",\"text\":\"line {i}\"}}\n"))
        .collect();
    put(data, "team/ingest-journal.jsonl", &journal);
    put(
        data,
        "team/aliases.jsonl",
        "{\"from\":\"a0\",\"to\":\"a1\"}\n",
    );
    put(data, "team/documents.json", "{\"docs\":[\"x\"]}\n");
    put(
        data,
        "ops/recall-journal.jsonl",
        "{\"at\":\"t\",\"seq\":1}\n",
    );
    put(data, "state/settings.json", "{\"janitor\":\"propose\"}");
    put(data, "team/vectors.jsonl", TEAM_SIDECAR);
    put(data, "ops/vectors.jsonl", OPS_SIDECAR);
    put(data, "logs/server.log", "not store content\n");
    put(data, "state/server.json", "{}");
    if let Some(d) = tokens.parent() {
        let _ = std::fs::create_dir_all(d);
    }
    let _ = std::fs::write(tokens, "{\"version\":1,\"entries\":[]}\n");
}

fn tree(root: &Path) -> BTreeMap<String, Vec<u8>> {
    fn walk(root: &Path, dir: &Path, acc: &mut BTreeMap<String, Vec<u8>>) {
        let Ok(rd) = std::fs::read_dir(dir) else {
            return;
        };
        for e in rd.flatten() {
            let p = e.path();
            if p.is_dir() {
                walk(root, &p, acc);
                continue;
            }
            let rel = p
                .strip_prefix(root)
                .map(|r| r.to_string_lossy().into_owned())
                .unwrap_or_default();
            let skip = rel.starts_with("logs/")
                || rel == "state/server.json"
                || rel.contains(".sqlite3")
                || rel.ends_with("/vectors.jsonl");
            if !skip {
                acc.insert(rel, std::fs::read(&p).unwrap_or_default());
            }
        }
    }
    let mut acc = BTreeMap::new();
    walk(root, root, &mut acc);
    acc
}

async fn migrate(src: &Side, dst: &Side) {
    preflight(src, dst, false)
        .await
        .unwrap_or_else(|e| panic!("preflight: {e}"));
    copy(src, dst, Opts::default())
        .await
        .unwrap_or_else(|e| panic!("copy: {e}"));
    let (a, b) = (digest(src).await, digest(dst).await);
    let (a, b) = (
        a.unwrap_or_else(|e| panic!("{e}")),
        b.unwrap_or_else(|e| panic!("{e}")),
    );
    assert_eq!(compare(&a, &b), None, "{} -> {}", src.label, dst.label);
    assert_eq!(a.totals(), (3, 6, 3));
}

fn sqlite(dir: &Path) -> Side {
    Side::sqlite(&dir.join(DEFAULT_FILE)).unwrap_or_else(|e| panic!("{e}"))
}

fn assert_same_tree(a: &Path, b: &Path) {
    let (x, y) = (tree(a), tree(b));
    assert_eq!(
        x.keys().collect::<Vec<_>>(),
        y.keys().collect::<Vec<_>>(),
        "file sets"
    );
    for (k, v) in &x {
        assert_eq!(Some(v), y.get(k), "{k} differs");
    }
}

#[tokio::test]
async fn filesystem_to_sqlite_and_back_is_byte_identical() {
    let root = temp_dir("memory-migrate-");
    let (a, s, b) = (
        root.path().join("a"),
        root.path().join("s"),
        root.path().join("b"),
    );
    let (ta, tb) = (
        root.path().join("ta/tokens.json"),
        root.path().join("tb/tokens.json"),
    );
    fixture(&a, &ta).await;
    let _ = std::fs::create_dir_all(&s);
    let fs_a = Side::filesystem(&a, &ta);
    let db = sqlite(&s);
    migrate(&fs_a, &db).await;
    let fs_b = Side::filesystem(&b, &tb);
    migrate(&db, &fs_b).await;
    assert_same_tree(&a, &b);
    assert_eq!(std::fs::read(&ta).ok(), std::fs::read(&tb).ok());
    assert_eq!(
        std::fs::read_to_string(b.join("ops/vectors.jsonl"))
            .ok()
            .as_deref(),
        Some(OPS_SIDECAR),
        "a sidecar of f32-origin values comes back byte for byte"
    );
    assert!(!b.join("logs").exists() && !b.join("state/server.json").exists());
}

#[tokio::test]
async fn a_destination_that_holds_data_is_refused_without_resume() {
    let root = temp_dir("memory-migrate-");
    let (a, s) = (root.path().join("a"), root.path().join("s"));
    let ta = root.path().join("tokens.json");
    fixture(&a, &ta).await;
    let _ = std::fs::create_dir_all(&s);
    let (src, dst) = (Side::filesystem(&a, &ta), sqlite(&s));
    migrate(&src, &dst).await;
    let e = preflight(&src, &dst, false).await.err().unwrap_or_default();
    assert!(e.contains("already holds data"), "{e}");
    assert!(preflight(&src, &dst, true).await.is_ok());
}

#[tokio::test]
async fn several_spaces_in_one_namespace_cannot_become_a_sidecar() {
    let root = temp_dir("memory-migrate-");
    let (a, s, b) = (
        root.path().join("a"),
        root.path().join("s"),
        root.path().join("b"),
    );
    let ta = root.path().join("tokens.json");
    fixture(&a, &ta).await;
    let _ = std::fs::create_dir_all(&s);
    let db = sqlite(&s);
    migrate(&Side::filesystem(&a, &ta), &db).await;
    let other = memory_store::vectors::SpaceHeader {
        id: "m1@1".into(),
        model: "m1".into(),
        dimensions: 1,
        revision: None,
    };
    let row = memory_store::vectors::VectorRow {
        namespace: "team".into(),
        space_id: "m1@1".into(),
        hash: "hx".into(),
        memory_id: "a1".into(),
        v: vec![1.0],
    };
    if let Some(v) = &db.vectors {
        ok(v.upsert(&other, vec![row]).await, "upsert");
    }
    let e = preflight(&db, &Side::filesystem(&b, &ta), false)
        .await
        .err()
        .unwrap_or_default();
    assert!(
        e.contains("namespace team holds vectors in 2 embedding spaces"),
        "{e}"
    );
}

#[tokio::test]
async fn an_interrupted_copy_resumes_to_the_same_digest() {
    for k in [0, 1, 3, 4, 7, 9, 10] {
        let root = temp_dir("memory-migrate-kill-");
        let (a, s, b) = (
            root.path().join("a"),
            root.path().join("s"),
            root.path().join("b"),
        );
        let (ta, tb) = (root.path().join("ta.json"), root.path().join("tb.json"));
        fixture(&a, &ta).await;
        let _ = std::fs::create_dir_all(&s);
        let src = Side::filesystem(&a, &ta);
        for dst in [sqlite(&s), Side::filesystem(&b, &tb)] {
            let cut = copy(
                &src,
                &dst,
                Opts {
                    fail_after: Some(k),
                },
            )
            .await;
            assert!(cut.is_err(), "k={k} must interrupt");
            preflight(&src, &dst, true)
                .await
                .unwrap_or_else(|e| panic!("k={k}: {e}"));
            copy(&src, &dst, Opts::default())
                .await
                .unwrap_or_else(|e| panic!("k={k} resume: {e}"));
            let (x, y) = (digest(&src).await, digest(&dst).await);
            let (x, y) = (
                x.unwrap_or_else(|e| panic!("{e}")),
                y.unwrap_or_else(|e| panic!("{e}")),
            );
            assert_eq!(compare(&x, &y), None, "k={k} {}", dst.label);
        }
    }
}

fn free_port() -> u16 {
    std::net::TcpListener::bind("127.0.0.1:0")
        .and_then(|l| l.local_addr())
        .map_or(1, |a| a.port())
}

fn config(home: &Path, data: &Path, tokens: &Path) -> PathBuf {
    let path = home.join("memory.json");
    let body = JsonValue::Object(vec![
        (
            "dataDir".into(),
            JsonValue::String(data.to_string_lossy().into()),
        ),
        (
            "tokenStorePath".into(),
            JsonValue::String(tokens.to_string_lossy().into()),
        ),
        (
            "storageDriver".into(),
            JsonValue::String("filesystem".into()),
        ),
        ("embeddingDriver".into(), JsonValue::String("none".into())),
        (
            "listenAddress".into(),
            JsonValue::String("127.0.0.1".into()),
        ),
        (
            "listenPort".into(),
            JsonValue::Number(f64::from(free_port())),
        ),
    ]);
    put(home, "memory.json", &body.to_json_pretty_string());
    use std::os::unix::fs::PermissionsExt as _;
    let _ = std::fs::set_permissions(&path, std::fs::Permissions::from_mode(0o600));
    path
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

#[tokio::test]
async fn the_cli_switches_after_verifying_and_verify_only_catches_a_planted_change() {
    let home = temp_dir("memory-migrate-home-");
    let (data, tokens) = (home.path().join("data"), home.path().join("tokens.json"));
    fixture(&data, &tokens).await;
    let cfg = config(home.path(), &data, &tokens);
    let c = cfg.to_string_lossy().into_owned();
    let before = std::fs::read_to_string(&cfg).unwrap_or_default();

    let (code, out, err) = cli(
        home.path(),
        &[
            "migrate-store",
            "--config",
            &c,
            "--to",
            "sqlite",
            "--dry-run",
        ],
    )
    .await;
    assert_eq!(code, 0, "{err:?}");
    assert!(
        out.iter()
            .any(|l| l.contains("3 memories in 2 namespace(s)")),
        "{out:?}"
    );
    assert!(
        !data.join(DEFAULT_FILE).exists(),
        "a dry run writes nothing"
    );

    let (code, out, err) = cli(
        home.path(),
        &["migrate-store", "--config", &c, "--to", "sqlite"],
    )
    .await;
    assert_eq!(code, 0, "{err:?}");
    assert!(out.iter().any(|l| l.starts_with("switched")), "{out:?}");
    let after = JsonValue::from_json_str(&std::fs::read_to_string(&cfg).unwrap_or_default())
        .unwrap_or(JsonValue::Null);
    assert_eq!(
        after.get("storageDriver").and_then(JsonValue::as_str),
        Some("sqlite")
    );
    let runs: Vec<PathBuf> = std::fs::read_dir(home.path().join(".memory/migrations"))
        .map(|rd| rd.flatten().map(|e| e.path()).collect())
        .unwrap_or_default();
    assert_eq!(runs.len(), 1);
    assert_eq!(
        std::fs::read_to_string(runs[0].join("config.before.json")).ok(),
        Some(before)
    );
    assert!(data.join("team/memories").is_dir(), "the source stays");

    let (code, _, err) = cli(
        home.path(),
        &[
            "migrate-store",
            "--config",
            &c,
            "--to",
            "filesystem",
            "--verify-only",
        ],
    )
    .await;
    assert_eq!(code, 0, "{err:?}");
    put(&data, "team/documents.json", "{\"docs\":[\"planted\"]}\n");
    let (code, _, err) = cli(
        home.path(),
        &[
            "migrate-store",
            "--config",
            &c,
            "--to",
            "filesystem",
            "--verify-only",
        ],
    )
    .await;
    assert_eq!(code, 1);
    assert!(
        err.iter().any(|l| l.contains("state: team/documents.json")),
        "{err:?}"
    );
    let (code, _, err) = cli(
        home.path(),
        &["migrate-store", "--config", &c, "--to", "sqlite"],
    )
    .await;
    assert_eq!(code, 1);
    assert!(
        err.iter().any(|l| l.contains("already stores in sqlite")),
        "{err:?}"
    );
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
async fn filesystem_through_postgres_and_sqlite_back_to_filesystem() {
    let Some(url) = database_url() else {
        eprintln!("note: PostgreSQL migrate-store lane skipped (set MEMORY_TEST_DATABASE_URL)");
        return;
    };
    let root = temp_dir("memory-migrate-pg-");
    let (a, s, b) = (
        root.path().join("a"),
        root.path().join("s"),
        root.path().join("b"),
    );
    let (ta, tb) = (root.path().join("ta.json"), root.path().join("tb.json"));
    fixture(&a, &ta).await;
    let _ = std::fs::create_dir_all(&s);
    let sch = schema();
    let pg = Side::postgres("postgres test", &url, Some(&sch))
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let fs_a = Side::filesystem(&a, &ta);
    migrate(&fs_a, &pg).await;
    let db = sqlite(&s);
    migrate(&pg, &db).await;
    let fs_b = Side::filesystem(&b, &tb);
    migrate(&db, &fs_b).await;
    assert_same_tree(&a, &b);
    pg.close().await;
    let mut pc: tokio_postgres::Config = url.parse().unwrap_or_else(|e| panic!("{e}"));
    pc.ssl_mode(tokio_postgres::config::SslMode::Disable);
    let (client, conn) = pc.connect(NoTls).await.unwrap_or_else(|e| panic!("{e}"));
    tokio::spawn(async move {
        let _ = conn.await;
    });
    let dropped: Result<u64, StoreError> = client
        .execute(&format!("drop schema if exists {sch} cascade"), &[])
        .await
        .map_err(|e| StoreError::message(e.to_string()));
    ok(dropped, "drop schema");
}
