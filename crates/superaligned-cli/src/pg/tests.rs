use std::io::{BufRead, BufReader, Write};
use std::net::TcpListener;
use std::sync::{Arc, Mutex};

use sha2::{Digest as _, Sha256};

use super::*;

fn home() -> PathBuf {
    let p = std::env::temp_dir().join(format!("nm-pgh-{}", uuid::Uuid::new_v4()));
    let _ = std::fs::create_dir_all(&p);
    p
}

#[cfg(unix)]
fn mode(p: &Path) -> u32 {
    crate::platform::mode(p).unwrap_or(0)
}

#[test]
fn binaries_are_shared_and_each_data_dir_gets_its_own_cluster() {
    let a = Layout::at("/Users/me", "/Users/me/.superaligned/data");
    let b = Layout::at("/Users/me", "/srv/bench/store");
    assert_eq!(a, Layout::local("/Users/me"));
    assert_eq!(a.root, Path::new("/Users/me/.superaligned/postgres"));
    assert_eq!(a.root, b.root);
    assert_eq!(
        a.dist("18.6.1", "aarch64-apple-darwin"),
        Path::new("/Users/me/.superaligned/postgres/dist/18.6.1-aarch64-apple-darwin")
    );
    assert_eq!(a.dist("18.6.1", "t"), b.dist("18.6.1", "t"));
    assert_eq!(
        a.install_file(),
        Path::new("/Users/me/.superaligned/postgres/install.json")
    );
    assert_eq!(a.install_file(), b.install_file());
    assert_eq!(
        a.data(),
        Path::new("/Users/me/.superaligned/data/postgres/data")
    );
    assert_eq!(
        a.run(),
        Path::new("/Users/me/.superaligned/data/postgres/run")
    );
    assert_eq!(
        a.log(),
        Path::new("/Users/me/.superaligned/data/postgres/postgres.log")
    );
    assert_eq!(b.data(), Path::new("/srv/bench/store/postgres/data"));
    assert_eq!(b.run(), Path::new("/srv/bench/store/postgres/run"));
    assert_eq!(b.log(), Path::new("/srv/bench/store/postgres/postgres.log"));
}

#[cfg(unix)]
#[test]
fn each_cluster_gets_its_own_socket_dir() {
    let h = home();
    let hs = h.to_string_lossy().into_owned();
    let long = "x".repeat(80);
    let a = Layout::at(&hs, &h.join(&long).join("a").to_string_lossy());
    let b = Layout::at(&hs, &h.join(&long).join("b").to_string_lossy());
    let sa = a.socket_dir().unwrap_or_else(|e| panic!("{e}"));
    let sb = b.socket_dir().unwrap_or_else(|e| panic!("{e}"));
    assert_ne!(sa, sb);
    assert_ne!(
        sa,
        a.run(),
        "a long cluster path falls back to a hashed temp dir"
    );
    let short_a = Layout::at(&hs, &h.join("a").to_string_lossy());
    let short_b = Layout::at(&hs, &h.join("b").to_string_lossy());
    assert_ne!(short_a.socket_dir().ok(), short_b.socket_dir().ok());
    let _ = std::fs::remove_dir_all(&sa);
    let _ = std::fs::remove_dir_all(&sb);
    let _ = std::fs::remove_dir_all(&h);
}

#[test]
fn install_json_round_trips_privately() {
    let h = home();
    let l = Layout::local(&h.to_string_lossy());
    assert_eq!(read_install(&l), Ok(None));
    assert!(!installed(&l));
    let pin = pins::pin("aarch64-apple-darwin").unwrap_or_else(|| panic!("no pin"));
    let i = Install::of(&pin);
    assert_eq!(write_install(&l, &i), Ok(()));
    assert_eq!(read_install(&l), Ok(Some(i)));
    #[cfg(unix)]
    {
        assert_eq!(mode(&l.install_file()), 0o600);
        assert_eq!(mode(&l.root), 0o700);
    }
    let raw = std::fs::read_to_string(l.install_file()).unwrap_or_default();
    assert!(raw.contains("\"pg\": \"18.6.1\""), "{raw}");
    assert!(
        raw.contains("\"target\": \"aarch64-apple-darwin\""),
        "{raw}"
    );
    assert!(raw.contains(pin.sha256), "{raw}");
    let _ = std::fs::write(l.install_file(), "{");
    assert!(read_install(&l).is_err());
    let _ = std::fs::remove_dir_all(&h);
}

#[cfg(unix)]
#[test]
fn private_dirs_are_tightened_and_symlinks_refused() {
    let h = home();
    let d = h.join("a/b");
    let _ = std::fs::create_dir_all(&d);
    let _ = crate::platform::set_mode(&d, 0o755);
    let uid = private_dir(&d)
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("no uid"));
    assert_eq!(mode(&d), 0o700);
    assert_eq!(owned_private_dir(&d, uid), Ok(()));
    assert!(owned_private_dir(&d, uid + 1).is_err());
    let link = h.join("link");
    let _ = std::os::unix::fs::symlink(&d, &link);
    assert!(
        private_dir(&link)
            .err()
            .unwrap_or_default()
            .contains("not a directory")
    );
    let _ = std::fs::remove_dir_all(&h);
}

#[test]
fn a_missing_password_file_is_an_error_naming_it() {
    let h = home();
    let l = Layout::local(&h.to_string_lossy());
    let e = l.password().err().unwrap_or_default();
    assert!(e.contains(&l.password_file().display().to_string()), "{e}");
    let _ = std::fs::create_dir_all(&l.cluster);
    let _ = std::fs::write(l.password_file(), "pw\n");
    assert_eq!(l.password(), Ok("pw".to_owned()));
    let _ = std::fs::remove_dir_all(&h);
}

#[cfg(unix)]
#[test]
fn unix_clusters_use_a_socket_and_never_touch_a_password() {
    let h = home();
    let l = Layout::local(&h.to_string_lossy());
    assert_eq!(l.init_auth(), Ok(None));
    assert!(matches!(l.addr(), Ok(cluster::Addr::Socket(_))));
    assert!(!l.password_file().exists());
    let expected = l.expected_dsn().unwrap_or_else(|e| panic!("{e}"));
    assert!(expected.is_some());
    let dsn = expected.unwrap_or_default();
    assert!(l.is_local_dsn(&dsn));
    assert!(!l.is_local_dsn("postgres://bfm@127.0.0.1:54329/bfm"));
    let _ = std::fs::remove_dir_all(&h);
}

#[cfg(unix)]
#[test]
fn is_local_dsn_survives_home_slash_normalization_and_tmpdir_drift() {
    let base = home();
    let long = base.join("a".repeat(80));
    let _ = std::fs::create_dir_all(&long);

    let slashed_home = format!("{}//", long.to_string_lossy().replace('/', "//"));
    let clean_home = long.to_string_lossy().into_owned();
    let l_slashed = Layout::local(&slashed_home);
    let l_clean = Layout::local(&clean_home);
    assert_eq!(l_slashed, l_clean);

    let uid = l_clean.owner_uid().unwrap_or_else(|e| panic!("{e}"));
    let tmp_a = Path::new("/var/folders/ab/cdefgh/T/");
    let tmp_b = Path::new("/tmp");
    let sock_a = cluster::socket_dir(&l_slashed.run(), tmp_a, uid);
    let sock_b = cluster::socket_dir(&l_clean.run(), tmp_b, uid);
    assert_ne!(sock_a, sock_b);

    let dsn_a = cluster::dsn(&cluster::Addr::Socket(sock_a), &cluster::NEW);
    let dsn_b = cluster::dsn(&cluster::Addr::Socket(sock_b), &cluster::NEW);
    assert!(l_clean.is_local_dsn(&dsn_a), "dsn_a={dsn_a}");
    assert!(l_slashed.is_local_dsn(&dsn_b), "dsn_b={dsn_b}");

    let short_dir = base.join("short");
    let _ = std::fs::create_dir_all(&short_dir);
    let l_short = Layout::local(&short_dir.to_string_lossy());
    let unnormalized_run = PathBuf::from(format!(
        "{}//run",
        l_short.cluster.to_string_lossy().replace('/', "//")
    ));
    let dsn_unnormalized = cluster::dsn(&cluster::Addr::Socket(unnormalized_run), &cluster::NEW);
    assert!(l_short.is_local_dsn(&dsn_unnormalized));

    assert!(!l_clean.is_local_dsn("postgres://postgres:postgres@127.0.0.1:55482/bfm_gate"));
    assert!(!l_clean.is_local_dsn(
        "postgresql:///other?user=bfm&host=%2Ftmp%2Fmemory-501-00000000&port=5432&sslmode=disable"
    ));
    assert!(!l_clean.is_local_dsn(
        "postgresql:///bfm?user=other&host=%2Ftmp%2Fmemory-501-00000000&port=5432&sslmode=disable"
    ));
    assert!(!l_clean.is_local_dsn(&format!(
        "postgresql:///bfm?user=bfm&host=%2Ftmp%2Fmemory-{}-00000000&port=5432&sslmode=disable",
        uid + 1
    )));
    assert!(!l_clean.is_local_dsn(&format!(
        "postgresql:///bfm?user=bfm&host=%2Ftmp%2Fmemory-{uid}-deadbeef&port=5432&sslmode=disable"
    )));
    assert!(!l_clean.is_local_dsn(&format!(
        "postgresql:///bfm?user=bfm&host={}&port=5432&sslmode=disable",
        cluster::fallback_name(&l_clean.run(), uid)
    )));
    assert!(!l_clean.is_local_dsn(&format!("{dsn_a}&application_name=evil")));
    assert!(!l_clean.is_local_dsn(&dsn_a.replace("postgresql:///", "postgresql://evil@/")));

    let _ = std::fs::remove_dir_all(&base);
}

#[cfg(unix)]
#[test]
fn unix_socket_dsn_round_trips_through_bfm_engine_parse_config() {
    let dsn = cluster::dsn(
        &cluster::Addr::Socket(PathBuf::from("/tmp/memory-501-deadbeef")),
        &cluster::NEW,
    );
    assert_eq!(
        dsn,
        "postgresql:///bfm?user=bfm&host=%2Ftmp%2Fmemory-501-deadbeef&port=5432&sslmode=disable"
    );
    let toml_raw = format!("database_url = \"{dsn}\"\n");
    let val = bfm_engine::core::toml_json::parse(&toml_raw).unwrap_or_else(|e| panic!("{e}"));
    let cfg =
        bfm_engine::service::config::parse_config(&val, &bfm_engine::core::compat::Env::new())
            .unwrap_or_else(|e| panic!("{}", e.text()));
    assert_eq!(cfg.database_url, dsn);
}

#[cfg(not(unix))]
#[test]
fn non_unix_clusters_get_a_password_and_loopback_tcp() {
    let h = home();
    let l = Layout::local(&h.to_string_lossy());
    assert_eq!(l.init_auth(), Ok(Some(l.password_file())));
    let pw = l.password().unwrap_or_else(|e| panic!("{e}"));
    assert!(!pw.is_empty());
    match l.addr() {
        Ok(cluster::Addr::Tcp { port, password }) => {
            assert!(port > 0);
            assert_eq!(password, pw);
        }
        other => panic!("{other:?}"),
    }
    let _ = std::fs::remove_dir_all(&h);
}

#[test]
fn debug_output_hides_the_password_and_the_one_in_the_dsn() {
    let addr = cluster::Addr::Tcp {
        port: 49152,
        password: "s3cret".to_owned(),
    };
    let run = Running {
        dsn: cluster::dsn(&addr, &cluster::NEW),
        password: addr.password().map(str::to_owned),
        names: cluster::NEW,
        started: true,
        dist: PathBuf::from("/d"),
        data: PathBuf::from("/x"),
    };
    let d = format!("{run:?}");
    assert!(!d.contains("s3cret"), "{d}");
    assert!(d.contains("127.0.0.1:49152"), "{d}");
}

#[tokio::test]
async fn serve_never_downloads_a_missing_dist() {
    let h = home();
    let l = Layout::local(&h.to_string_lossy());
    assert_eq!(
        ensure_running(&l).await.err().unwrap_or_default(),
        not_installed()
    );
    let pin = pins::pin("aarch64-apple-darwin").unwrap_or_else(|| panic!("no pin"));
    let _ = write_install(&l, &Install::of(&pin));
    assert_eq!(
        ensure_running(&l).await.err().unwrap_or_default(),
        not_installed()
    );
    assert!(!l.root.join("dist").exists());
    let _ = std::fs::remove_dir_all(&h);
}

#[tokio::test]
async fn a_missing_cluster_beside_an_upgrade_backup_is_not_reinitialized() {
    let h = home();
    let l = Layout::local(&h.to_string_lossy());
    let pin = pins::pin("aarch64-apple-darwin").unwrap_or_else(|| panic!("no pin"));
    let inst = Install::of(&pin);
    let _ = write_install(&l, &inst);
    let pg = cluster::bin(&l.dist(&inst.pg, &inst.target), "postgres");
    let _ = std::fs::create_dir_all(pg.parent().unwrap_or(Path::new(".")));
    let _ = std::fs::write(&pg, "");
    let backup = l.cluster.join("data.pg17-1700000000");
    let _ = std::fs::create_dir_all(&backup);
    let err = ensure_running(&l).await.err().unwrap_or_default();
    assert!(err.contains(&backup.display().to_string()), "{err}");
    assert!(!l.data().exists());
    let _ = std::fs::remove_dir_all(&h);
}

#[cfg(unix)]
#[tokio::test]
async fn a_dump_lands_in_the_file_and_a_failed_one_leaves_none() {
    let h = home();
    let out = h.join("a.dump");
    let mut ok = tokio::process::Command::new("sh");
    ok.args(["-c", "printf dumped"]);
    assert!(dump_into(&mut ok, &out).await.is_ok());
    assert_eq!(std::fs::read_to_string(&out).unwrap_or_default(), "dumped");
    assert_eq!(mode(&out), 0o600);
    let bad = h.join("b.dump");
    let mut fail = tokio::process::Command::new("sh");
    fail.args(["-c", "echo nope >&2; exit 3"]);
    let e = dump_into(&mut fail, &bad).await.err().unwrap_or_default();
    assert!(e.contains("nope"), "{e}");
    assert!(!bad.exists());
    let _ = std::fs::remove_dir_all(&h);
}

fn mock_tarball(d: &Path) -> Vec<u8> {
    let top = d.join("src/postgresql-18.6.1-test");
    std::fs::create_dir_all(top.join("bin")).unwrap_or_else(|e| panic!("{e}"));
    for b in ["postgres", "initdb", "pg_ctl", "psql"] {
        let name = format!("{b}{}", std::env::consts::EXE_SUFFIX);
        std::fs::write(top.join("bin").join(name), "#!/bin/sh\n").unwrap_or_else(|e| panic!("{e}"));
    }
    let out = d.join("pg.tar.gz");
    let ok = std::process::Command::new(crate::platform::tar_program())
        .arg("-czf")
        .arg(&out)
        .arg("-C")
        .arg(d.join("src"))
        .arg("postgresql-18.6.1-test")
        .status()
        .is_ok_and(|s| s.success());
    assert!(ok);
    std::fs::read(out).unwrap_or_else(|e| panic!("{e}"))
}

fn serve_tarball(body: Vec<u8>) -> u16 {
    let l = TcpListener::bind("127.0.0.1:0").unwrap_or_else(|e| panic!("{e}"));
    let port = l.local_addr().unwrap_or_else(|e| panic!("{e}")).port();
    std::thread::spawn(move || {
        for s in l.incoming() {
            let Ok(mut s) = s else { continue };
            let Ok(cloned) = s.try_clone() else {
                continue;
            };
            let mut r = BufReader::new(cloned);
            let mut line = String::new();
            while r.read_line(&mut line).is_ok_and(|n| n > 2) {
                line.clear();
            }
            let head = format!(
                "HTTP/1.1 200 OK\r\nContent-Length: {}\r\nConnection: close\r\n\r\n",
                body.len()
            );
            let _ = s.write_all(head.as_bytes());
            let _ = s.write_all(&body);
        }
    });
    port
}

fn fake_pin(bytes: &[u8]) -> Pin {
    let sha: &'static str = Box::leak(dist::hex(&Sha256::digest(bytes)).into_boxed_str());
    Pin {
        version: "18.6.1",
        target: "test",
        sha256: sha,
        size: bytes.len() as u64,
    }
}

#[tokio::test]
async fn install_with_progress_downloads_verifies_sha256_and_cleans_up_failures() {
    let h = home();
    let bytes = mock_tarball(&h);
    let port = serve_tarball(bytes.clone());
    let l = Layout::local(&h.to_string_lossy());
    let client = http_client().unwrap_or_else(|e| panic!("{e}"));

    let mut bad_pin = fake_pin(&bytes);
    bad_pin.sha256 = "0000";
    let err = install_with_progress(
        &l,
        &bad_pin,
        &client,
        Some(&format!("http://127.0.0.1:{port}/pg.tar.gz")),
        None,
    )
    .await
    .err()
    .unwrap_or_default();
    assert!(err.contains("checksum"), "{err}");
    assert!(!installed(&l));

    let p = fake_pin(&bytes);
    let seen = Arc::new(Mutex::new(Vec::new()));
    let s = Arc::clone(&seen);
    let tick = move |d: u64, t: u64| {
        if let Ok(mut guard) = s.lock() {
            guard.push((d, t));
        }
    };
    let out = install_with_progress(
        &l,
        &p,
        &client,
        Some(&format!("http://127.0.0.1:{port}/pg.tar.gz")),
        Some(&tick),
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert!(!out.is_empty());
    assert!(installed(&l));
    let total = bytes.len() as u64;
    let recorded = seen.lock().map(|g| g.clone()).unwrap_or_default();
    assert_eq!(recorded.first(), Some(&(0, total)));
    assert_eq!(recorded.last(), Some(&(total, total)));
    let _ = std::fs::remove_dir_all(&h);
}

#[cfg(unix)]
#[tokio::test]
async fn local_pg18_cluster_starts_serves_attached_dsn_and_stops_cleanly() {
    let prefix = std::env::var_os("BFM_TEST_PG_PREFIX").map_or_else(
        || PathBuf::from("/opt/homebrew/opt/postgresql@18"),
        PathBuf::from,
    );
    if !dist::installed(&prefix) {
        return;
    }
    let h = home();
    let l = Layout::local(&h.to_string_lossy());
    let pin = host_pin().unwrap_or_else(|e| panic!("{e}"));
    private_dir(&l.root).unwrap_or_else(|e| panic!("{e}"));
    private_dir(&l.root.join("dist")).unwrap_or_else(|e| panic!("{e}"));
    let dst = l.dist(pin.version, pin.target);
    std::os::unix::fs::symlink(&prefix, &dst).unwrap_or_else(|e| panic!("{e}"));
    write_install(&l, &Install::of(&pin)).unwrap_or_else(|e| panic!("{e}"));

    assert_eq!(attached(&l).await, Ok(None));
    let run = ensure_running(&l).await.unwrap_or_else(|e| panic!("{e}"));
    assert!(run.started);
    assert_eq!(attached(&l).await, Ok(Some(run.dsn.clone())));
    assert!(l.is_local_dsn(&run.dsn));

    let store = bfm_engine::store::postgres::open_postgres_storage(
        bfm_engine::store::postgres::PostgresOptions {
            url: run.dsn.clone(),
            schema: None,
            pool_max: None,
        },
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    let _ = store.close().await;

    run.stop_if_started()
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(attached(&l).await, Ok(None));
    let _ = std::fs::remove_dir_all(&h);
}

#[test]
fn proc_status_uid_parser_detects_root_and_non_root() {
    assert_eq!(
        parse_proc_uid_is_root("Name:\tsuperaligned\nUid:\t0\t0\t0\t0\n"),
        Some(true)
    );
    assert_eq!(
        parse_proc_uid_is_root("Name:\tsuperaligned\nUid:\t1000\t0\t0\t0\n"),
        Some(true)
    );
    assert_eq!(
        parse_proc_uid_is_root("Name:\tsuperaligned\nUid:\t1000\t1000\t1000\t1000\n"),
        Some(false)
    );
    assert_eq!(parse_proc_uid_is_root("Name:\tsuperaligned\n"), None);
}
