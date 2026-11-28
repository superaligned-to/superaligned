use super::*;

#[cfg(unix)]
use std::os::unix::fs::PermissionsExt as _;

fn home() -> PathBuf {
    let p = std::env::temp_dir().join(format!("nm-pgh-{}", uuid::Uuid::new_v4()));
    let _ = std::fs::create_dir_all(&p);
    p
}

#[cfg(unix)]
fn mode(p: &Path) -> u32 {
    std::fs::metadata(p).map_or(0, |m| m.permissions().mode() & 0o777)
}

#[test]
fn binaries_are_shared_and_each_data_dir_gets_its_own_cluster() {
    let a = Layout::at("/Users/me", "/Users/me/.bfm/data");
    let b = Layout::at("/Users/me", "/srv/bench/store");
    assert_eq!(a.root, Path::new("/Users/me/.bfm/postgres"));
    assert_eq!(a.root, b.root);
    assert_eq!(
        a.dist("18.6.1", "aarch64-apple-darwin"),
        Path::new("/Users/me/.bfm/postgres/dist/18.6.1-aarch64-apple-darwin")
    );
    assert_eq!(a.dist("18.6.1", "t"), b.dist("18.6.1", "t"));
    assert_eq!(
        a.install_file(),
        Path::new("/Users/me/.bfm/postgres/install.json")
    );
    assert_eq!(a.install_file(), b.install_file());
    assert_eq!(a.data(), Path::new("/Users/me/.bfm/data/postgres/data"));
    assert_eq!(a.run(), Path::new("/Users/me/.bfm/data/postgres/run"));
    assert_eq!(
        a.log(),
        Path::new("/Users/me/.bfm/data/postgres/postgres.log")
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
    let l = Layout::at(&h.to_string_lossy(), &h.join("data").to_string_lossy());
    assert_eq!(read_install(&l), Ok(None));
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
    let _ = std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755));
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
    let l = Layout::at(&h.to_string_lossy(), &h.join("data").to_string_lossy());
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
    let l = Layout::at(&h.to_string_lossy(), &h.join("data").to_string_lossy());
    assert_eq!(l.init_auth(), Ok(None));
    assert!(matches!(l.addr(), Ok(cluster::Addr::Socket(_))));
    assert!(!l.password_file().exists());
    let _ = std::fs::remove_dir_all(&h);
}

#[cfg(not(unix))]
#[test]
fn non_unix_clusters_get_a_password_and_loopback_tcp() {
    let h = home();
    let l = Layout::at(&h.to_string_lossy(), &h.join("data").to_string_lossy());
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
    let l = Layout::at(&h.to_string_lossy(), &h.join("data").to_string_lossy());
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
async fn resolve_leaves_other_drivers_alone_and_refuses_without_a_dist() {
    let h = home();
    let hs = h.to_string_lossy().into_owned();
    let env = crate::core::compat::Env::new();
    let raw = |d: &str| {
        crate::core::toml_json::parse(&format!(
            "data_dir = \"{}\"\nstorage_driver = \"{d}\"\n",
            h.join("data").display()
        ))
        .unwrap_or(serde_json::Value::Null)
    };
    let mut lite = crate::service::config::parse_config(
        &raw("postgres\"\ndatabase_url = \"postgres://u@127.0.0.1:1/x"),
        &env,
        &hs,
    )
    .unwrap_or_else(|e| panic!("{}", e.text()));
    let before = lite.clone();
    assert!(matches!(resolve(&mut lite, &hs).await, Ok(None)));
    assert_eq!(lite, before);
    let mut emb = crate::service::config::parse_config(&raw("postgres-embedded"), &env, &hs)
        .unwrap_or_else(|e| panic!("{}", e.text()));
    assert_eq!(emb.database_url, None);
    assert_eq!(
        resolve(&mut emb, &hs).await.err().unwrap_or_default(),
        not_installed()
    );
    assert_eq!(emb.storage_driver, StorageDriver::PostgresEmbedded);
    let _ = std::fs::remove_dir_all(&h);
}

#[tokio::test]
async fn a_missing_cluster_beside_an_upgrade_backup_is_not_reinitialized() {
    let h = home();
    let l = Layout::at(&h.to_string_lossy(), &h.join("data").to_string_lossy());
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
