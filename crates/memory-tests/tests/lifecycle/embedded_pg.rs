#![recursion_limit = "256"]

use std::path::Path;

use memory_cli::backend::open_backend;
use memory_cli::dispatch::main_fn;
use memory_cli::pg_embedded::pins::{self, Pin};
use memory_cli::pg_embedded::target::{host, target};
use memory_cli::pg_embedded::{
    Layout, cluster, dist, ensure_running, install, read_install, resolve, upgrade,
};
use memory_cli::sys::Sys;
use memory_core::js_json::JsonValue;
use memory_service::config::{Config, StorageDriver, parse_config};
use memory_service::env_compat::Env;
use memory_tests::{TempDir, temp_dir};
use tokio_postgres::NoTls;

const PG17: [(&str, &str); 6] = [
    (
        "aarch64-apple-darwin",
        "f4b2ff0587d80b6f22bf09ec2d133a3c2949b6423318d3fed0f4ddddddf2f004",
    ),
    (
        "x86_64-apple-darwin",
        "edb44b25cf8bffec60fa300fbe100fa4238bf2cab4f4bd98d4b7255c61780df3",
    ),
    (
        "x86_64-unknown-linux-gnu",
        "aa8e2e97574bd789119ac01f1dddcd7a038c84e5c308d7b753018618258f0fbd",
    ),
    (
        "aarch64-unknown-linux-gnu",
        "edaab3230a014680ebedd836824962628f66ceabd94c36ba3f953bf9e04dc166",
    ),
    (
        "x86_64-unknown-linux-musl",
        "f554c6a5d232da640ba256ea1a26b8f7dd38621295998268aad3be79e7a60fd0",
    ),
    (
        "aarch64-unknown-linux-musl",
        "1791b7126eafafa519996fcca88f5c4066e659879d73fe7bcceacb994de02776",
    ),
];

fn enabled() -> bool {
    if std::env::var("MEMORY_TEST_EMBEDDED_PG").as_deref() == Ok("1") {
        memory_service::tls::install_crypto_provider();
        return true;
    }
    eprintln!("skipped: set MEMORY_TEST_EMBEDDED_PG=1 to download PostgreSQL and run this lane");
    false
}

struct Halt(Layout);

impl Drop for Halt {
    fn drop(&mut self) {
        let Ok(dists) = std::fs::read_dir(self.0.root.join("dist")) else {
            return;
        };
        for d in dists.flatten() {
            for data in [self.0.data(), self.0.cluster.join("data.next")] {
                let _ = std::process::Command::new(d.path().join("bin/pg_ctl"))
                    .arg("-D")
                    .arg(&data)
                    .args(["-m", "immediate", "-w", "stop"])
                    .output();
            }
        }
        if let Ok(uid) =
            std::fs::metadata(&self.0.cluster).map(|m| std::os::unix::fs::MetadataExt::uid(&m))
        {
            let sock = cluster::socket_dir(&self.0.run(), &std::env::temp_dir(), uid);
            if sock != self.0.run() {
                let _ = std::fs::remove_dir_all(sock);
            }
        }
    }
}

fn host_pin() -> Pin {
    let t = target(&host()).unwrap_or_else(|e| panic!("{e}"));
    pins::pin(t).unwrap_or_else(|| panic!("no pin for {t}"))
}

fn client() -> reqwest::Client {
    reqwest::Client::builder()
        .build()
        .unwrap_or_else(|e| panic!("{e}"))
}

fn long_home() -> TempDir {
    let d = temp_dir("nm-embedded-pg-");
    let deep = d.path().join("h".repeat(40));
    std::fs::create_dir_all(&deep).unwrap_or_else(|e| panic!("{e}"));
    d
}

fn home_of(d: &TempDir) -> String {
    d.path().join("h".repeat(40)).to_string_lossy().into_owned()
}

fn config(home: &str, driver: &str) -> Config {
    let raw = JsonValue::from_json_str(&format!(
        r#"{{"dataDir":"{home}/data","tokenStorePath":"{home}/tokens.json","storageDriver":"{driver}","embeddingApiKey":"sk-test","namespaces":[{{"name":"team"}}]}}"#
    ))
    .unwrap_or_else(|e| panic!("{e}"));
    parse_config(&raw, &Env::new(), home).unwrap_or_else(|e| panic!("{}", e.text()))
}

async fn query(dsn: &str, sql: &str) -> Vec<String> {
    let (c, conn) = tokio_postgres::connect(dsn, NoTls)
        .await
        .unwrap_or_else(|e| panic!("{dsn}: {e}"));
    let task = tokio::spawn(conn);
    let rows = c
        .simple_query(sql)
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"));
    drop(c);
    let _ = task.await;
    rows.into_iter()
        .filter_map(|m| match m {
            tokio_postgres::SimpleQueryMessage::Row(r) => r.get(0).map(str::to_owned),
            _ => None,
        })
        .collect()
}

async fn stopped(l: &Layout, version: &str, target: &str) -> bool {
    !cluster::running(&l.dist(version, target), &l.data()).await
}

#[tokio::test(flavor = "multi_thread")]
async fn a_downloaded_cluster_starts_serves_stops_and_keeps_its_rows() {
    if !enabled() {
        return;
    }
    let d = long_home();
    let home = home_of(&d);
    let l = Layout::at(&home, &format!("{home}/data"));
    let _halt = Halt(l.clone());
    let pin = host_pin();

    let lines = install(&l, &pin, &client())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(lines[0].contains(pin.version), "{lines:?}");
    assert_eq!(
        read_install(&l).ok().flatten().map(|i| i.sha256),
        Some(pin.sha256.to_owned())
    );
    assert!(
        !l.root
            .join("dist")
            .join(format!("{}.part", pin.file()))
            .exists()
    );

    let mut cfg = config(&home, "postgres-embedded");
    let first = resolve(&mut cfg, &home)
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("not resolved"));
    assert!(first.started);
    assert_eq!(cfg.storage_driver, StorageDriver::Postgres);
    assert_eq!(cfg.database_url.as_deref(), Some(first.dsn.as_str()));
    let sock = cluster::pid_socket(&l.data()).unwrap_or_else(|| panic!("no socket"));
    assert!(cluster::socket_len(&sock) <= cluster::SOCKET_MAX);
    assert!(cluster::socket_len(&l.run()) > cluster::SOCKET_MAX);
    assert!(!sock.starts_with(&l.cluster), "{}", sock.display());
    let conf = std::fs::read_to_string(l.data().join(cluster::CONF)).unwrap_or_default();
    assert!(conf.contains("listen_addresses = ''"), "{conf}");

    let backend = open_backend(&cfg).await.unwrap_or_else(|e| panic!("{e}"));
    backend.close().await;

    let store =
        memory_store::postgres::open_postgres_storage(memory_store::postgres::PostgresOptions {
            url: first.dsn.clone(),
            schema: Some("stored_graph".to_owned()),
            cache: None,
        })
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    memory_tests::stored_graph::run(&store.storage(), 3, 60).await;
    store.close().await.unwrap_or_else(|e| panic!("{e}"));

    query(
        &first.dsn,
        "create table probe (id int primary key, note text)",
    )
    .await;
    query(
        &first.dsn,
        "insert into probe values (1, 'a'), (2, 'b'), (3, 'c')",
    )
    .await;

    let other = Layout::at(&home, &format!("{home}/other-data"));
    let _halt_other = Halt(other.clone());
    let second = ensure_running(&other)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(second.started, "another dataDir gets its own cluster");
    assert_ne!(second.dsn, first.dsn);
    assert_ne!(other.data(), l.data());
    assert_eq!(
        query(
            &second.dsn,
            "select count(*) from pg_tables where tablename = 'probe'"
        )
        .await,
        ["0"]
    );
    second.stop().await.unwrap_or_else(|e| panic!("{e}"));
    assert!(!stopped(&l, pin.version, pin.target).await);

    let again = ensure_running(&l).await.unwrap_or_else(|e| panic!("{e}"));
    assert!(!again.started);
    assert_eq!(again.dsn, first.dsn);
    again
        .stop_if_started()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(!stopped(&l, pin.version, pin.target).await);

    first
        .stop_if_started()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(stopped(&l, pin.version, pin.target).await);

    let restarted = ensure_running(&l).await.unwrap_or_else(|e| panic!("{e}"));
    assert!(restarted.started);
    assert_eq!(
        query(&restarted.dsn, "select count(*) from probe").await,
        ["3"]
    );
    restarted.stop().await.unwrap_or_else(|e| panic!("{e}"));

    let cfg_file = Path::new(&home).join("memory.json");
    let body = config(&home, "postgres-embedded").to_json_value();
    std::fs::write(&cfg_file, body.to_json_pretty_string()).unwrap_or_else(|e| panic!("{e}"));
    let mut perm = std::fs::metadata(&cfg_file)
        .unwrap_or_else(|e| panic!("{e}"))
        .permissions();
    std::os::unix::fs::PermissionsExt::set_mode(&mut perm, 0o600);
    std::fs::set_permissions(&cfg_file, perm).unwrap_or_else(|e| panic!("{e}"));
    let sys = Sys {
        home: home.clone(),
        cwd: home.clone(),
        env: Env::from([("MEMORY_NO_PROMPT".to_owned(), "1".to_owned())]),
    };
    let args: Vec<String> = ["export", "--config", &cfg_file.to_string_lossy()]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let out = main_fn(&args, &sys).await;
    assert_eq!(out.exit_code, 0, "{:?}", out.err);
    assert!(out.out[0].contains("export-header"), "{:?}", out.out);
    assert!(
        stopped(&l, pin.version, pin.target).await,
        "the CLI stops what it started"
    );
}

#[tokio::test(flavor = "multi_thread")]
async fn a_previous_major_cluster_upgrades_with_pg_upgrade_and_keeps_a_backup() {
    if !enabled() {
        return;
    }
    let d = long_home();
    let home = home_of(&d);
    let l = Layout::at(&home, &format!("{home}/data"));
    let _halt = Halt(l.clone());
    let pin = host_pin();
    let old = Pin {
        version: "17.11.1",
        target: pin.target,
        sha256: PG17
            .iter()
            .find(|(t, _)| *t == pin.target)
            .map(|(_, s)| *s)
            .unwrap_or_else(|| panic!("no 17 pin for {}", pin.target)),
        size: 0,
    };

    install(&l, &old, &client())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let run = ensure_running(&l).await.unwrap_or_else(|e| panic!("{e}"));
    query(&run.dsn, "create table probe (id int primary key)").await;
    query(&run.dsn, "insert into probe select generate_series(1, 250)").await;
    run.stop().await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(l.data_version().as_deref().map(str::trim), Some("17"));

    let lines = install(&l, &pin, &client())
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        lines.iter().any(|x| x.contains("memory postgres upgrade")),
        "{lines:?}"
    );
    assert_eq!(
        read_install(&l).ok().flatten().map(|i| i.pg),
        Some("17.11.1".to_owned())
    );
    let still = ensure_running(&l).await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        query(&still.dsn, "show server_version_num").await[0].get(..2),
        Some("17")
    );
    still.stop().await.unwrap_or_else(|e| panic!("{e}"));

    let u = upgrade::prepare(&l, &pin).unwrap_or_else(|e| panic!("{e}"));
    let lines = upgrade::run(&l, &u, "test")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(lines[0].contains("17.11.1 to 18.6.1"), "{lines:?}");
    assert_eq!(l.data_version().as_deref().map(str::trim), Some("18"));
    assert_eq!(
        read_install(&l).ok().flatten().map(|i| i.pg),
        Some(pin.version.to_owned())
    );
    assert!(l.cluster.join("data.pg17-test/PG_VERSION").exists());
    assert!(dist::installed(&l.dist(old.version, old.target)));
    assert!(!l.cluster.join("data.next").exists());

    let after = ensure_running(&l).await.unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        query(&after.dsn, "select count(*) from probe").await,
        ["250"]
    );
    after.stop().await.unwrap_or_else(|e| panic!("{e}"));
}
