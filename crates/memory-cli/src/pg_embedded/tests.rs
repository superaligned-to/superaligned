use super::*;

fn home() -> PathBuf {
    let p = std::env::temp_dir().join(format!("nm-pgh-{}", uuid::Uuid::new_v4()));
    let _ = std::fs::create_dir_all(&p);
    p
}

fn mode(p: &Path) -> u32 {
    std::fs::metadata(p).map_or(0, |m| m.permissions().mode() & 0o777)
}

#[test]
fn the_layout_lives_under_the_memory_home() {
    let l = Layout::at("/Users/me");
    assert_eq!(l.root, Path::new("/Users/me/.memory/postgres"));
    assert_eq!(
        l.dist("18.6.1", "aarch64-apple-darwin"),
        Path::new("/Users/me/.memory/postgres/dist/18.6.1-aarch64-apple-darwin")
    );
    assert_eq!(l.data(), Path::new("/Users/me/.memory/postgres/data"));
    assert_eq!(l.run(), Path::new("/Users/me/.memory/postgres/run"));
    assert_eq!(
        l.log(),
        Path::new("/Users/me/.memory/postgres/postgres.log")
    );
    assert_eq!(
        l.install_file(),
        Path::new("/Users/me/.memory/postgres/install.json")
    );
}

#[test]
fn install_json_round_trips_privately() {
    let h = home();
    let l = Layout::at(&h.to_string_lossy());
    assert_eq!(read_install(&l), Ok(None));
    let pin = pins::pin("aarch64-apple-darwin").unwrap_or_else(|| panic!("no pin"));
    let i = Install::of(&pin);
    assert_eq!(write_install(&l, &i), Ok(()));
    assert_eq!(read_install(&l), Ok(Some(i)));
    assert_eq!(mode(&l.install_file()), 0o600);
    assert_eq!(mode(&l.root), 0o700);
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

#[test]
fn private_dirs_are_tightened_and_symlinks_refused() {
    let h = home();
    let d = h.join("a/b");
    let _ = std::fs::create_dir_all(&d);
    let _ = std::fs::set_permissions(&d, std::fs::Permissions::from_mode(0o755));
    let uid = private_dir(&d).unwrap_or_else(|e| panic!("{e}"));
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

#[tokio::test]
async fn serve_never_downloads_a_missing_dist() {
    let h = home();
    let l = Layout::at(&h.to_string_lossy());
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
    let env = memory_service::env_compat::Env::new();
    let raw = |d: &str| {
        memory_core::js_json::JsonValue::from_json_str(&format!(
            r#"{{"dataDir":"{}","storageDriver":"{d}"}}"#,
            h.join("data").display()
        ))
        .unwrap_or(memory_core::js_json::JsonValue::Null)
    };
    let mut fs = memory_service::config::parse_config(&raw("filesystem"), &env, &hs)
        .unwrap_or_else(|e| panic!("{}", e.text()));
    let before = fs.clone();
    assert!(matches!(resolve(&mut fs, &hs).await, Ok(None)));
    assert_eq!(fs, before);
    let mut emb = memory_service::config::parse_config(&raw("postgres-embedded"), &env, &hs)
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
    let l = Layout::at(&h.to_string_lossy());
    let pin = pins::pin("aarch64-apple-darwin").unwrap_or_else(|| panic!("no pin"));
    let inst = Install::of(&pin);
    let _ = write_install(&l, &inst);
    let bin = l.dist(&inst.pg, &inst.target).join("bin");
    let _ = std::fs::create_dir_all(&bin);
    let _ = std::fs::write(bin.join("postgres"), "");
    let backup = l.root.join("data.pg17-1700000000");
    let _ = std::fs::create_dir_all(&backup);
    let err = ensure_running(&l).await.err().unwrap_or_default();
    assert!(err.contains(&backup.display().to_string()), "{err}");
    assert!(!l.data().exists());
    let _ = std::fs::remove_dir_all(&h);
}
