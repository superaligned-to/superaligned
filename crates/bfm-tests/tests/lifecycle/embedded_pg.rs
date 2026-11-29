#![recursion_limit = "256"]

use std::path::Path;

use bfm_cli::dispatch::main_fn;
use bfm_cli::pg_embedded::pins::{self, Pin};
use bfm_cli::pg_embedded::target::{host, target};
use bfm_cli::pg_embedded::{Layout, cluster, ensure_running, install, read_install, resolve};
use bfm_cli::sys::Sys;
use bfm_engine::core::compat::Env;
use bfm_engine::service::config::{Config, StorageDriver, parse_config};
use bfm_tests::{TempDir, temp_dir};
use serde_json::Value;
use tokio_postgres::NoTls;

fn enabled() -> bool {
    if bfm_engine::core::compat::env_var("BFM_TEST_EMBEDDED_PG").as_deref() == Some("1") {
        bfm_engine::service::tls::install_crypto_provider();
        return true;
    }
    eprintln!("skipped: set BFM_TEST_EMBEDDED_PG=1 to download PostgreSQL and run this lane");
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
                let _ = std::process::Command::new(cluster::bin(&d.path(), "pg_ctl"))
                    .arg("-D")
                    .arg(&data)
                    .args(["-m", "immediate", "-w", "stop"])
                    .output();
            }
        }
        if let Some(uid) = std::fs::metadata(&self.0.cluster)
            .ok()
            .and_then(|m| bfm_cli::platform::uid(&m))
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
    let raw = serde_json::from_str::<Value>(&format!(
        r#"{{"data_dir":"{home}/data","storage_driver":"{driver}","embedding_api_key":"sk-test"}}"#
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
    let conf = std::fs::read_to_string(l.data().join(cluster::CONF)).unwrap_or_default();
    match l
        .running_addr()
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("no address"))
    {
        cluster::Addr::Socket(sock) => {
            assert!(cluster::socket_len(&sock) <= cluster::SOCKET_MAX);
            assert!(cluster::socket_len(&l.run()) > cluster::SOCKET_MAX);
            assert!(!sock.starts_with(&l.cluster), "{}", sock.display());
            assert!(conf.contains("listen_addresses = ''"), "{conf}");
        }
        cluster::Addr::Tcp { .. } => {
            assert!(conf.contains("listen_addresses = '127.0.0.1'"), "{conf}");
        }
    }

    let store = bfm_engine::store::postgres::open_postgres_storage(
        bfm_engine::store::postgres::PostgresOptions {
            url: first.dsn.clone(),
            schema: Some("stored_graph".to_owned()),
            cache: None,
            pool_max: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    bfm_tests::stored_graph::run(&store.storage(), 3, 60).await;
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

    let cfg_file = Path::new(&home).join("bfm.toml");
    let raw = serde_json::json!({
        "data_dir": format!("{home}/data"),
        "storage_driver": "postgres-embedded",
        "embedding_api_key": "sk-test",
        "backup_driver": "filesystem",
        "backup_dir": format!("{home}/backups"),
    });
    let body = parse_config(&raw, &Env::new(), &home)
        .unwrap_or_else(|e| panic!("{}", e.text()))
        .to_json_value();
    std::fs::write(&cfg_file, bfm_engine::core::toml_json::to_string(&body))
        .unwrap_or_else(|e| panic!("{e}"));
    bfm_cli::platform::set_mode(&cfg_file, 0o600).unwrap_or_else(|e| panic!("{e}"));
    let sys = Sys {
        home: home.clone(),
        cwd: home.clone(),
        env: Env::from([("BFM_NO_PROMPT".to_owned(), "1".to_owned())]),
    };
    let args: Vec<String> = ["backup", "now", "--config", &cfg_file.to_string_lossy()]
        .iter()
        .map(|s| (*s).to_owned())
        .collect();
    let out = main_fn(&args, &sys).await;
    assert_eq!(out.exit_code, 0, "{:?}", out.err);
    assert!(out.out[0].starts_with("backed up to"), "{:?}", out.out);
    assert!(
        stopped(&l, pin.version, pin.target).await,
        "the CLI stops what it started"
    );
}
