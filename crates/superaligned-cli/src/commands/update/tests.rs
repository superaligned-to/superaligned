use std::collections::HashMap;
use std::sync::Arc;

use tokio::io::{AsyncReadExt as _, AsyncWriteExt as _};
use tokio::net::TcpListener;

use super::install::old_backup_path;
use super::*;
use crate::args::strs;
#[cfg(unix)]
use std::os::unix::fs::MetadataExt as _;

#[cfg(unix)]
use crate::pg::dist::sha256_file;

fn temp_dir(tag: &str) -> PathBuf {
    let p = std::env::temp_dir().join(format!(
        "sa-update-{tag}-{}-{}",
        std::process::id(),
        uuid::Uuid::new_v4().simple()
    ));
    fs::create_dir_all(&p).unwrap_or_else(|e| panic!("{e}"));
    p
}

fn sys_for(home: &Path, base_url: Option<&str>) -> Sys {
    let mut env = Env::new();
    if let Some(u) = base_url {
        env.insert("SUPERALIGNED_RELEASE_BASE_URL".to_owned(), u.to_owned());
    }
    let h = home.to_string_lossy().into_owned();
    Sys {
        home: h.clone(),
        cwd: h,
        env,
    }
}

async fn start_bytes_server(routes: HashMap<String, (u16, &'static str, Vec<u8>)>) -> String {
    let listener = TcpListener::bind("127.0.0.1:0")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let port = listener.local_addr().map(|a| a.port()).unwrap_or(0);
    let routes = Arc::new(routes);
    tokio::spawn(async move {
        loop {
            let Ok((mut sock, _)) = listener.accept().await else {
                return;
            };
            let routes = Arc::clone(&routes);
            tokio::spawn(async move {
                let mut buf = [0u8; 4096];
                let n = sock.read(&mut buf).await.unwrap_or(0);
                let req = String::from_utf8_lossy(&buf[..n]);
                let path = req
                    .lines()
                    .next()
                    .and_then(|l| l.split_whitespace().nth(1))
                    .unwrap_or("/");
                let (status, ct, body) = routes
                    .get(path)
                    .cloned()
                    .unwrap_or_else(|| (404, "text/plain", b"not found".to_vec()));
                let head = format!(
                    "HTTP/1.1 {status} OK\r\ncontent-type: {ct}\r\ncontent-length: {}\r\nconnection: close\r\n\r\n",
                    body.len()
                );
                let _ = sock.write_all(head.as_bytes()).await;
                let _ = sock.write_all(&body).await;
                let _ = sock.shutdown().await;
            });
        }
    });
    format!("http://127.0.0.1:{port}")
}

#[cfg(unix)]
fn write_exec_script(path: &Path, body: &str) {
    if let Some(p) = path.parent() {
        fs::create_dir_all(p).unwrap_or_else(|e| panic!("{e}"));
    }
    fs::write(path, body).unwrap_or_else(|e| panic!("{e}"));
    crate::platform::set_mode(path, 0o755).unwrap_or_else(|e| panic!("{e}"));
}

#[cfg(unix)]
fn make_release_archive_opts(
    root: &Path,
    version: &str,
    fail_main: bool,
    fail_worker: bool,
) -> (Vec<u8>, String) {
    let stage = root.join(format!("stage-{}", uuid::Uuid::new_v4().simple()));
    fs::create_dir_all(&stage).unwrap_or_else(|e| panic!("{e}"));
    let main_script = if fail_main {
        "#!/bin/sh\necho broken >&2\nexit 1\n".to_owned()
    } else {
        format!("#!/bin/sh\necho \"superaligned {version}\"\n")
    };
    let worker_script = if fail_worker {
        "#!/bin/sh\necho broken worker >&2\nexit 1\n".to_owned()
    } else {
        format!("#!/bin/sh\necho \"superaligned-worker {version}\"\n")
    };
    write_exec_script(&stage.join("superaligned"), &main_script);
    write_exec_script(&stage.join("superaligned-worker"), &worker_script);
    write_exec_script(
        &stage.join("aclp-hook"),
        &format!("#!/bin/sh\necho \"aclp-hook {version}\"\n"),
    );
    let archive = root.join(format!("archive-{}.tar.gz", uuid::Uuid::new_v4().simple()));
    let status = crate::platform::command("tar")
        .arg("-czf")
        .arg(&archive)
        .arg("-C")
        .arg(&stage)
        .arg("superaligned")
        .arg("superaligned-worker")
        .arg("aclp-hook")
        .status()
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(status.success());
    let sha = sha256_file(&archive).unwrap_or_else(|e| panic!("{e}"));
    let bytes = fs::read(&archive).unwrap_or_else(|e| panic!("{e}"));
    (bytes, sha)
}

#[cfg(unix)]
fn make_release_archive(root: &Path, version: &str, fail_version: bool) -> (Vec<u8>, String) {
    make_release_archive_opts(root, version, fail_version, false)
}

#[cfg(unix)]
fn current_uid_of(dir: &Path) -> u32 {
    let probe = dir.join(format!("uid-probe-{}", uuid::Uuid::new_v4().simple()));
    fs::write(&probe, b"").unwrap_or_else(|e| panic!("{e}"));
    let uid = fs::metadata(&probe)
        .map(|m| m.uid())
        .unwrap_or_else(|e| panic!("{e}"));
    let _ = fs::remove_file(&probe);
    uid
}

#[cfg(unix)]
#[tokio::test]
async fn extract_ignores_archive_ownership() {
    let root = temp_dir("owner");
    let stage = root.join("stage");
    write_exec_script(&stage.join("superaligned"), "#!/bin/sh\necho ok\n");
    let gnu = crate::platform::command("tar")
        .arg("--version")
        .output()
        .is_ok_and(|o| String::from_utf8_lossy(&o.stdout).contains("GNU tar"));
    let owner_args: &[&str] = if gnu {
        &["--owner=4242", "--group=4242", "--numeric-owner"]
    } else {
        &["--uid", "4242", "--gid", "4242"]
    };
    let archive = root.join("foreign.tar.gz");
    let status = crate::platform::command("tar")
        .args(owner_args)
        .arg("-czf")
        .arg(&archive)
        .arg("-C")
        .arg(&stage)
        .arg("superaligned")
        .status()
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(status.success());
    let listing = crate::platform::command("tar")
        .args(["--numeric-owner", "-tvzf"])
        .arg(&archive)
        .output()
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(
        String::from_utf8_lossy(&listing.stdout).contains("4242"),
        "{}",
        String::from_utf8_lossy(&listing.stdout)
    );

    let out = root.join("out");
    fs::create_dir_all(&out).unwrap_or_else(|e| panic!("{e}"));
    install::extract_archive(&archive, &out)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let own_uid = current_uid_of(&root);
    let extracted = fs::metadata(out.join("superaligned")).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(extracted.uid(), own_uid);

    let dst = root.join("bin").join("superaligned");
    fs::create_dir_all(root.join("bin")).unwrap_or_else(|e| panic!("{e}"));
    let stage = install::stage_bin(&out.join("superaligned"), &dst)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    install::swap_binary(&stage, &dst, false).unwrap_or_else(|e| panic!("{e}"));
    let installed = fs::metadata(&dst).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(installed.uid(), own_uid);
    assert_eq!(installed.mode() & 0o777, 0o755);

    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
fn host_target() -> &'static str {
    release_target_for(std::env::consts::OS, std::env::consts::ARCH).unwrap_or("linux-x86_64")
}

#[cfg(unix)]
fn host_os_arch() -> (String, String) {
    if release_target_for(std::env::consts::OS, std::env::consts::ARCH).is_ok() {
        (
            std::env::consts::OS.to_owned(),
            std::env::consts::ARCH.to_owned(),
        )
    } else {
        ("linux".to_owned(), "x86_64".to_owned())
    }
}

#[test]
fn semver_parses_normalizes_and_orders_versions() {
    let parse = |s: &str| SemVer::parse(s).unwrap_or_else(|e| panic!("{s}: {e}"));
    assert_eq!(parse("v0.2.1").to_string(), "0.2.1");
    assert_eq!(parse("0.2.1+build.42"), parse("0.2.1"));
    assert!(parse("0.2.2") > parse("0.2.1"));
    assert!(parse("0.2.10") > parse("0.2.2"));
    assert!(parse("1.0.0") > parse("0.9.9"));
    assert!(parse("1.0.0-1") < parse("1.0.0-alpha"));
    assert!(parse("1.0.0-alpha") < parse("1.0.0-alpha.1"));
    assert!(parse("1.0.0-alpha.2") < parse("1.0.0-alpha.10"));
    assert!(parse("1.0.0-alpha.10") < parse("1.0.0-beta.1"));
    assert!(parse("1.0.0-rc.1") < parse("1.0.0"));
    for bad in [
        "", "1.2", "1.2.3.4", "01.2.3", "1.2.x", "1.2.3-", "1.2.3+", "vv1.0.0",
    ] {
        assert!(SemVer::parse(bad).is_err(), "{bad} should fail");
    }
}

#[test]
fn release_target_maps_all_supported_platforms() {
    assert_eq!(
        release_target_for("macos", "aarch64").ok(),
        Some("darwin-arm64")
    );
    assert_eq!(
        release_target_for("macos", "x86_64").ok(),
        Some("darwin-x86_64")
    );
    assert_eq!(
        release_target_for("linux", "x86_64").ok(),
        Some("linux-x86_64")
    );
    assert_eq!(
        release_target_for("linux", "aarch64").ok(),
        Some("linux-aarch64")
    );
    assert_eq!(
        release_target_for("windows", "x86_64").ok(),
        Some("windows-x86_64")
    );
    assert_eq!(
        release_target_for("windows", "aarch64").ok(),
        Some("windows-aarch64")
    );
    assert!(release_target_for("freebsd", "x86_64").is_err());
}

#[test]
fn checksum_parser_matches_plain_and_star_prefixed_entries() {
    let sha_a = "a".repeat(64);
    let sha_b = "B".repeat(64);
    let body = format!(
        "{sha_a}  superaligned-darwin-arm64.tar.gz\n{sha_b} *superaligned-linux-x86_64.tar.gz\nbadhash  superaligned-windows-x86_64.tar.gz\n"
    );
    assert_eq!(
        parse_checksum(&body, "superaligned-darwin-arm64.tar.gz"),
        Some(sha_a)
    );
    assert_eq!(
        parse_checksum(&body, "superaligned-linux-x86_64.tar.gz"),
        Some("b".repeat(64))
    );
    assert_eq!(
        parse_checksum(&body, "superaligned-windows-x86_64.tar.gz"),
        None
    );
    assert_eq!(parse_checksum(&body, "missing.tar.gz"), None);
}

#[test]
fn provenance_detects_desktop_homebrew_cargo_and_standalone() {
    let root = temp_dir("prov");
    let home = root.join("home");
    let home_s = home.to_string_lossy().into_owned();
    fs::create_dir_all(home.join(".superaligned")).unwrap_or_else(|e| panic!("{e}"));

    let hb = detect_provenance(
        Path::new("/opt/homebrew/Cellar/superaligned/0.2.1/bin/superaligned"),
        &home_s,
    );
    assert_eq!(hb.provenance, Provenance::Homebrew);
    assert_eq!(
        hb.provenance.refusal_message(),
        Some("superaligned was installed via Homebrew; run: brew upgrade superaligned")
    );

    let cg = detect_provenance(Path::new("/Users/dev/.cargo/bin/superaligned"), &home_s);
    assert_eq!(cg.provenance, Provenance::Cargo);
    assert_eq!(
        cg.provenance.refusal_message(),
        Some(
            "superaligned was installed via Cargo; pass --force to replace it with a release binary"
        )
    );

    let standalone_bin = root.join("bin/superaligned");
    let st = detect_provenance(&standalone_bin, &home_s);
    assert_eq!(st.provenance, Provenance::Standalone);
    assert_eq!(st.provenance.refusal_message(), None);

    let direct_app = detect_provenance(
        Path::new("/Applications/Superaligned.app/Contents/MacOS/superaligned"),
        &home_s,
    );
    assert_eq!(direct_app.provenance, Provenance::Desktop);
    assert_eq!(
        direct_app.provenance.refusal_message(),
        Some(
            "superaligned is managed by Superaligned Desktop; update from Superaligned Desktop, or pass --force to replace it with a standalone install"
        )
    );

    let managed_bin = home.join(".local/bin/superaligned");
    fs::create_dir_all(managed_bin.parent().unwrap_or(&home)).unwrap_or_else(|e| panic!("{e}"));
    fs::write(&managed_bin, "bin").unwrap_or_else(|e| panic!("{e}"));
    let marker = json!({
        "channel": "production",
        "appPath": "/Applications/Superaligned.app",
        "target": managed_bin.to_string_lossy(),
        "mode": "copy"
    });
    fs::write(
        home.join(".superaligned/cli-managed.json"),
        marker.to_string(),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let desk = detect_provenance(&managed_bin, &home_s);
    assert_eq!(desk.provenance, Provenance::Desktop);
    assert_eq!(desk.install_target, managed_bin);
    assert!(desk.marker_path.is_some());

    #[cfg(unix)]
    {
        let app_bin = root.join("Superaligned.app/Contents/MacOS/superaligned");
        write_exec_script(&app_bin, "#!/bin/sh\necho 0.2.1\n");
        let link = root.join("links/superaligned");
        fs::create_dir_all(link.parent().unwrap_or(&root)).unwrap_or_else(|e| panic!("{e}"));
        std::os::unix::fs::symlink(&app_bin, &link).unwrap_or_else(|e| panic!("{e}"));
        let sym = detect_provenance(&link, &home_s);
        assert_eq!(sym.provenance, Provenance::Desktop);
    }

    let _ = fs::remove_dir_all(&root);
}

#[test]
fn help_text_and_passive_cache_rules_behave_as_specified() {
    let text = usage().join("\n");
    for flag in [
        "--check",
        "--version",
        "--force",
        "--no-restart",
        "--json",
        "--config",
    ] {
        assert!(text.contains(flag), "missing {flag}: {text}");
    }
    assert!(!text.contains('\u{2014}') && !text.contains('\u{2013}'));

    let empty_env = Env::new();
    assert!(should_check_update(&strs(&["doctor"]), &empty_env, true));
    assert!(!should_check_update(&strs(&["doctor"]), &empty_env, false));
    for skip in [
        &["serve"][..],
        &["service", "status"],
        &["update"],
        &["update", "--check"],
        &["hook"],
        &["--help"],
        &["-h"],
        &["--version"],
        &["doctor", "--help"],
        &["recall", "hi", "--json"],
        &["--config", "/tmp/a.toml", "serve"],
        &[],
    ] {
        assert!(
            !should_check_update(&strs(skip), &empty_env, true),
            "{skip:?} should skip update check"
        );
    }
    let mut ci_env = Env::new();
    ci_env.insert("CI".to_owned(), "true".to_owned());
    assert!(!should_check_update(&strs(&["doctor"]), &ci_env, true));

    let mut opt_out = Env::new();
    opt_out.insert("SUPERALIGNED_NO_UPDATE_CHECK".to_owned(), "1".to_owned());
    assert!(!should_check_update(&strs(&["doctor"]), &opt_out, true));

    let cache = UpdateCache {
        checked_at: 1_000_000,
        latest: "0.3.0".to_owned(),
    };
    assert!(cache_is_fresh(&cache, 1_000_000 + CACHE_TTL_SECS - 1));
    assert!(!cache_is_fresh(&cache, 1_000_000 + CACHE_TTL_SECS));

    assert_eq!(
        notice_for_versions("0.2.1", "0.3.0", || Provenance::Standalone),
        Some("Update available: superaligned 0.2.1 -> 0.3.0 (run: superaligned update)".to_owned())
    );
    let unused = || panic!("no notice is shown");
    assert_eq!(notice_for_versions("0.3.0", "0.3.0", unused), None);
    assert_eq!(notice_for_versions("0.4.0", "0.3.0", unused), None);
}

#[test]
fn update_notice_names_the_command_that_works_for_the_install() {
    for (provenance, how) in [
        (Provenance::Standalone, "run: superaligned update"),
        (Provenance::Homebrew, "run: brew upgrade superaligned"),
        (Provenance::Desktop, "managed by Superaligned Desktop"),
        (Provenance::Cargo, "installed via Cargo"),
    ] {
        assert_eq!(
            notice_for_versions("0.2.1", "0.3.0", || provenance),
            Some(format!(
                "Update available: superaligned 0.2.1 -> 0.3.0 ({how})"
            ))
        );
    }
}

#[test]
fn windows_swap_moves_existing_to_old_and_cleans_up_stale_backups() {
    let dir = temp_dir("winswap");
    let dst = dir.join("superaligned.exe");
    let src1 = dir.join("staged1.exe");
    let src2 = dir.join("staged2.exe");
    fs::write(&dst, b"v1").unwrap_or_else(|e| panic!("{e}"));
    fs::write(&src1, b"v2").unwrap_or_else(|e| panic!("{e}"));
    fs::write(&src2, b"v3").unwrap_or_else(|e| panic!("{e}"));

    swap_binary(&src1, &dst, true).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(fs::read(&dst).unwrap_or_default(), b"v2");
    assert_eq!(fs::read(old_backup_path(&dst)).unwrap_or_default(), b"v1");

    cleanup_stale_backups(&dir, ".exe");
    assert!(!old_backup_path(&dst).exists());

    swap_binary(&src2, &dst, true).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(fs::read(&dst).unwrap_or_default(), b"v3");
    let _ = fs::remove_dir_all(&dir);
}

#[test]
fn a_swap_passes_a_backup_that_cannot_be_removed() {
    let dir = temp_dir("locked-old");
    fs::create_dir_all(&dir).unwrap_or_else(|e| panic!("{e}"));
    let dst = dir.join("superaligned.exe");
    let src = dir.join(".superaligned.exe.new");
    let locked = old_backup_path(&dst);
    let spare = dir.join(format!("superaligned.exe.old.{}", std::process::id()));
    let unrelated = dir.join("superaligned.exe.old.keep");
    fs::write(&dst, b"v2").unwrap_or_else(|e| panic!("{e}"));
    fs::write(&src, b"v3").unwrap_or_else(|e| panic!("{e}"));
    fs::write(&unrelated, b"mine").unwrap_or_else(|e| panic!("{e}"));
    fs::create_dir(&locked).unwrap_or_else(|e| panic!("{e}"));

    swap_binary(&src, &dst, true).unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(fs::read(&dst).unwrap_or_default(), b"v3");
    assert_eq!(fs::read(&spare).unwrap_or_default(), b"v2");

    cleanup_stale_backups(&dir, ".exe");
    assert!(!spare.exists());
    assert!(locked.exists());
    assert!(unrelated.exists());
    let _ = fs::remove_dir_all(&dir);
}

#[cfg(unix)]
#[tokio::test]
async fn end_to_end_check_checksum_refusal_desktop_guard_and_atomic_update() {
    let root = temp_dir("e2e");
    let home = root.join("home");
    let bin_dir = root.join("bin");
    fs::create_dir_all(&home).unwrap_or_else(|e| panic!("{e}"));
    fs::create_dir_all(&bin_dir).unwrap_or_else(|e| panic!("{e}"));

    let main_bin = bin_dir.join("superaligned");
    let worker_bin = bin_dir.join("superaligned-worker");
    write_exec_script(&main_bin, "#!/bin/sh\necho \"superaligned 0.2.1\"\n");
    write_exec_script(
        &worker_bin,
        "#!/bin/sh\necho \"superaligned-worker 0.2.1\"\n",
    );

    let target = host_target();
    let (os, arch) = host_os_arch();
    let archive_name = format!("superaligned-{target}.tar.gz");
    let (archive_bytes, archive_sha) = make_release_archive(&root, "0.9.0", false);
    let manifest = json!({
        "version": "0.9.0",
        "tag": "v0.9.0",
        "pub_date": "2026-12-03T10:00:00Z",
        "assets": {
            target: { "file": archive_name, "sha256": archive_sha }
        }
    })
    .to_string();
    let checksums = format!("{archive_sha}  {archive_name}\n");

    let mut routes = HashMap::new();
    routes.insert(
        "/latest.json".to_owned(),
        (200, "application/json", manifest.into_bytes()),
    );
    routes.insert(
        "/checksums.txt".to_owned(),
        (200, "text/plain", checksums.into_bytes()),
    );
    routes.insert(
        format!("/{archive_name}"),
        (200, "application/gzip", archive_bytes.clone()),
    );
    let base_url = start_bytes_server(routes).await;
    let sys = sys_for(&home, Some(&base_url));

    let make_rt = |ver: &str, hook: ServiceHook| UpdateRuntime {
        current_version: ver.to_owned(),
        exe: main_bin.clone(),
        os: os.clone(),
        arch: arch.clone(),
        github_api_url: format!("{base_url}/api"),
        windows_rename_dance: false,
        service_hook: hook,
    };

    let check = run_update_with(
        &strs(&["--check", "--json"]),
        None,
        &sys,
        &make_rt("0.2.1", ServiceHook::Stub(|| ServiceRestart::NotLoaded)),
    )
    .await;
    assert_eq!(check.exit_code, 0, "{:?}", check.err);
    let check_doc: Value = serde_json::from_str(&check.out[0]).unwrap_or(Value::Null);
    assert_eq!(check_doc["current"], "0.2.1");
    assert_eq!(check_doc["latest"], "0.9.0");
    assert_eq!(check_doc["update_available"], true);
    assert_eq!(check_doc["managed_by"], "standalone");
    assert!(!update_cache_path(&sys.home).exists());

    let same = run_update_with(
        &strs(&["--json"]),
        None,
        &sys,
        &make_rt("0.9.0", ServiceHook::Stub(|| ServiceRestart::NotLoaded)),
    )
    .await;
    assert_eq!(same.exit_code, 0, "{:?}", same.err);
    let same_doc: Value = serde_json::from_str(&same.out[0]).unwrap_or(Value::Null);
    assert_eq!(same_doc["updated"], false);
    assert_eq!(same_doc["update_available"], false);

    let marker_dir = home.join(".superaligned");
    fs::create_dir_all(&marker_dir).unwrap_or_else(|e| panic!("{e}"));
    let marker_file = marker_dir.join("cli-managed.json");
    fs::write(
        &marker_file,
        json!({ "channel": "production", "target": main_bin.to_string_lossy() }).to_string(),
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let check_desk = run_update_with(
        &strs(&["--check", "--json"]),
        None,
        &sys,
        &make_rt("0.2.1", ServiceHook::Stub(|| ServiceRestart::NotLoaded)),
    )
    .await;
    assert_eq!(check_desk.exit_code, 0, "{:?}", check_desk.err);
    let check_desk_doc: Value = serde_json::from_str(&check_desk.out[0]).unwrap_or(Value::Null);
    assert_eq!(check_desk_doc["managed_by"], "desktop");

    let refused = run_update_with(
        &[],
        None,
        &sys,
        &make_rt("0.2.1", ServiceHook::Stub(|| ServiceRestart::NotLoaded)),
    )
    .await;
    assert_eq!(refused.exit_code, 1);
    assert!(refused.err[0].contains("managed by Superaligned Desktop"));
    assert!(marker_file.exists());

    let forced = run_update_with(
        &strs(&["--force", "--json"]),
        None,
        &sys,
        &make_rt("0.2.1", ServiceHook::Stub(|| ServiceRestart::Restarted)),
    )
    .await;
    assert_eq!(forced.exit_code, 0, "{:?}", forced.err);
    let forced_doc: Value = serde_json::from_str(&forced.out[0]).unwrap_or(Value::Null);
    assert_eq!(forced_doc["updated"], true);
    assert_eq!(forced_doc["service_restarted"], true);
    assert!(!marker_file.exists());

    let own_uid = current_uid_of(&root);
    for (bin, want) in [
        (&main_bin, "superaligned 0.9.0"),
        (&worker_bin, "superaligned-worker 0.9.0"),
        (&bin_dir.join("aclp-hook"), "aclp-hook 0.9.0"),
    ] {
        let out = crate::platform::command(bin)
            .arg("--version")
            .output()
            .unwrap_or_else(|e| panic!("{e}"));
        assert!(out.status.success());
        assert_eq!(String::from_utf8_lossy(&out.stdout).trim(), want);
        let meta = fs::metadata(bin).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(meta.uid(), own_uid, "{}", bin.display());
        assert_eq!(meta.mode() & 0o777, 0o755, "{}", bin.display());
    }

    let leftovers: Vec<String> = fs::read_dir(&bin_dir)
        .unwrap_or_else(|e| panic!("{e}"))
        .flatten()
        .map(|e| e.file_name().to_string_lossy().into_owned())
        .filter(|n| n.starts_with(".superaligned-update-"))
        .collect();
    assert!(leftovers.is_empty(), "leftover temp dirs: {leftovers:?}");

    let blocker = root.join("aclp-blocker");
    fs::write(&blocker, b"").unwrap_or_else(|e| panic!("{e}"));
    let mut warn_sys = sys.clone();
    warn_sys.env.insert(
        "ACLP_CONFIG_DIR".to_owned(),
        blocker.to_string_lossy().into_owned(),
    );
    let warn_res = run_update_with(
        &strs(&["--version", "0.9.0", "--json"]),
        None,
        &warn_sys,
        &make_rt(
            "0.9.0",
            ServiceHook::Stub(|| ServiceRestart::Failed("launchctl failed".to_owned())),
        ),
    )
    .await;
    assert_eq!(warn_res.exit_code, 0, "{:?}", warn_res.err);
    let warn_doc: Value = serde_json::from_str(&warn_res.out[0]).unwrap_or(Value::Null);
    assert_eq!(warn_doc["updated"], true);
    assert_eq!(warn_doc["service_restarted"], false);
    let warning = warn_doc["warning"].as_str().unwrap_or("");
    assert!(warning.contains("launchctl failed"), "{warning}");
    assert!(warning.contains("aclp-hook"), "{warning}");

    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[tokio::test]
async fn checksum_mismatch_and_broken_binary_refuse_to_touch_installed_files() {
    let root = temp_dir("fail");
    let home = root.join("home");
    let bin_dir = root.join("bin");
    fs::create_dir_all(&home).unwrap_or_else(|e| panic!("{e}"));
    fs::create_dir_all(&bin_dir).unwrap_or_else(|e| panic!("{e}"));

    let main_bin = bin_dir.join("superaligned");
    write_exec_script(&main_bin, "#!/bin/sh\necho \"superaligned 0.2.1\"\n");

    let target = host_target();
    let (os, arch) = host_os_arch();
    let archive_name = format!("superaligned-{target}.tar.gz");
    let (good_bytes, _) = make_release_archive(&root, "0.9.0", false);
    let bad_manifest = json!({
        "version": "0.9.0",
        "tag": "v0.9.0",
        "assets": {
            target: { "file": archive_name, "sha256": "0".repeat(64) }
        }
    })
    .to_string();
    let mut bad_routes = HashMap::new();
    bad_routes.insert(
        "/latest.json".to_owned(),
        (200, "application/json", bad_manifest.into_bytes()),
    );
    bad_routes.insert(
        format!("/{archive_name}"),
        (200, "application/gzip", good_bytes),
    );
    let bad_url = start_bytes_server(bad_routes).await;

    let rt = UpdateRuntime {
        current_version: "0.2.1".to_owned(),
        exe: main_bin.clone(),
        os: os.clone(),
        arch: arch.clone(),
        github_api_url: format!("{bad_url}/api"),
        windows_rename_dance: false,
        service_hook: ServiceHook::Stub(|| ServiceRestart::NotLoaded),
    };
    let bad = run_update_with(&[], None, &sys_for(&home, Some(&bad_url)), &rt).await;
    assert_eq!(bad.exit_code, 1);
    assert!(bad.err[0].contains("checksum mismatch"), "{:?}", bad.err);

    let (broken_bytes, broken_sha) = make_release_archive(&root, "0.9.1", true);
    let broken_manifest = json!({
        "version": "0.9.1",
        "tag": "v0.9.1",
        "assets": {
            target: { "file": archive_name, "sha256": broken_sha }
        }
    })
    .to_string();
    let mut broken_routes = HashMap::new();
    broken_routes.insert(
        "/latest.json".to_owned(),
        (200, "application/json", broken_manifest.into_bytes()),
    );
    broken_routes.insert(
        format!("/{archive_name}"),
        (200, "application/gzip", broken_bytes),
    );
    let broken_url = start_bytes_server(broken_routes).await;

    let broken = run_update_with(&[], None, &sys_for(&home, Some(&broken_url)), &rt).await;
    assert_eq!(broken.exit_code, 1);
    assert!(
        broken.err[0].contains("failed --version"),
        "{:?}",
        broken.err
    );

    let (broken_worker_bytes, broken_worker_sha) =
        make_release_archive_opts(&root, "0.9.2", false, true);
    let broken_worker_manifest = json!({
        "version": "0.9.2",
        "tag": "v0.9.2",
        "assets": {
            target: { "file": archive_name, "sha256": broken_worker_sha }
        }
    })
    .to_string();
    let mut broken_worker_routes = HashMap::new();
    broken_worker_routes.insert(
        "/latest.json".to_owned(),
        (200, "application/json", broken_worker_manifest.into_bytes()),
    );
    broken_worker_routes.insert(
        format!("/{archive_name}"),
        (200, "application/gzip", broken_worker_bytes),
    );
    let broken_worker_url = start_bytes_server(broken_worker_routes).await;

    let broken_worker =
        run_update_with(&[], None, &sys_for(&home, Some(&broken_worker_url)), &rt).await;
    assert_eq!(broken_worker.exit_code, 1);
    assert!(
        broken_worker.err[0].contains("failed --version"),
        "{:?}",
        broken_worker.err
    );

    let (good_bytes, good_sha) = make_release_archive(&root, "0.9.3", false);
    let good_manifest = json!({
        "version": "0.9.3",
        "tag": "v0.9.3",
        "assets": {
            target: { "file": archive_name, "sha256": good_sha }
        }
    })
    .to_string();
    let mut good_routes = HashMap::new();
    good_routes.insert(
        "/latest.json".to_owned(),
        (200, "application/json", good_manifest.into_bytes()),
    );
    good_routes.insert(
        format!("/{archive_name}"),
        (200, "application/gzip", good_bytes),
    );
    let good_url = start_bytes_server(good_routes).await;
    let blocked = install::stage_path(&bin_dir.join("superaligned-worker"));
    fs::create_dir_all(&blocked).unwrap_or_else(|e| panic!("{e}"));
    let unstaged = run_update_with(&[], None, &sys_for(&home, Some(&good_url)), &rt).await;
    assert_eq!(unstaged.exit_code, 1, "{:?}", unstaged.out);
    assert!(!install::stage_path(&main_bin).exists());
    assert!(!bin_dir.join("aclp-hook").exists());
    fs::remove_dir(&blocked).unwrap_or_else(|e| panic!("{e}"));

    let out = crate::platform::command(&main_bin)
        .arg("--version")
        .output()
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        String::from_utf8_lossy(&out.stdout).trim(),
        "superaligned 0.2.1"
    );

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn passive_check_refreshes_cache_and_emits_notice() {
    let root = temp_dir("passive");
    let home = root.join("home");
    fs::create_dir_all(&home).unwrap_or_else(|e| panic!("{e}"));
    let manifest = json!({
        "version": "9.9.9",
        "tag": "v9.9.9",
        "assets": {}
    })
    .to_string();
    let mut routes = HashMap::new();
    routes.insert(
        "/latest.json".to_owned(),
        (200, "application/json", manifest.into_bytes()),
    );
    let base_url = start_bytes_server(routes).await;
    let sys = sys_for(&home, Some(&base_url));

    let check = start_passive_check(&strs(&["doctor"]), &sys, true);
    let notice = finish_passive_check(check, "0.2.1", || Provenance::Standalone).await;
    assert_eq!(
        notice,
        Some("Update available: superaligned 0.2.1 -> 9.9.9 (run: superaligned update)".to_owned())
    );
    let cached = read_cache(&sys.home);
    assert_eq!(cached.as_ref().map(|c| c.latest.as_str()), Some("9.9.9"));

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn latest_json_404_falls_back_to_github_api_release_tag() {
    let mut routes = HashMap::new();
    routes.insert(
        "/api/latest".to_owned(),
        (
            200,
            "application/json",
            json!({ "tag_name": "v0.4.2" }).to_string().into_bytes(),
        ),
    );
    let base_url = start_bytes_server(routes).await;
    let client = build_http_client(METADATA_TIMEOUT).unwrap_or_else(|e| panic!("{e}"));
    let rel = fetch_latest_from(
        &client,
        &format!("{base_url}/missing/latest.json"),
        None,
        Some(&format!("{base_url}/api/latest")),
        "darwin-arm64",
    )
    .await
    .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(rel.version.to_string(), "0.4.2");
    assert_eq!(
        rel.download_base,
        "https://github.com/superaligned-to/superaligned/releases/download/v0.4.2"
    );
    assert_eq!(rel.asset_file, "superaligned-darwin-arm64.tar.gz");
    assert_eq!(rel.expected_sha256, None);
}

#[cfg(unix)]
#[tokio::test]
async fn force_on_desktop_app_symlink_replaces_symlink_without_touching_app_bundle() {
    let root = temp_dir("app-symlink");
    let home = root.join("home");
    let local_bin = home.join(".local/bin");
    let app_bin = root.join("Superaligned.app/Contents/MacOS/superaligned");
    fs::create_dir_all(&local_bin).unwrap_or_else(|e| panic!("{e}"));
    write_exec_script(&app_bin, "#!/bin/sh\necho \"superaligned 0.2.1-bundled\"\n");
    let link = local_bin.join("superaligned");
    std::os::unix::fs::symlink(&app_bin, &link).unwrap_or_else(|e| panic!("{e}"));

    let marker_dir = home.join(".superaligned");
    fs::create_dir_all(&marker_dir).unwrap_or_else(|e| panic!("{e}"));
    let marker_file = marker_dir.join("cli-managed.json");
    fs::write(
        &marker_file,
        json!({
            "channel": "production",
            "appPath": root.join("Superaligned.app").to_string_lossy(),
            "target": link.to_string_lossy(),
            "mode": "symlink"
        })
        .to_string(),
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let target = host_target();
    let (os, arch) = host_os_arch();
    let archive_name = format!("superaligned-{target}.tar.gz");
    let (archive_bytes, archive_sha) = make_release_archive(&root, "0.9.5", false);
    let manifest = json!({
        "version": "0.9.5",
        "tag": "v0.9.5",
        "assets": {
            target: { "file": archive_name, "sha256": archive_sha }
        }
    })
    .to_string();
    let mut routes = HashMap::new();
    routes.insert(
        "/latest.json".to_owned(),
        (200, "application/json", manifest.into_bytes()),
    );
    routes.insert(
        format!("/{archive_name}"),
        (200, "application/gzip", archive_bytes),
    );
    let base_url = start_bytes_server(routes).await;

    let rt = UpdateRuntime {
        current_version: "0.2.1".to_owned(),
        exe: app_bin.clone(),
        os,
        arch,
        github_api_url: format!("{base_url}/api"),
        windows_rename_dance: false,
        service_hook: ServiceHook::Stub(|| ServiceRestart::Restarted),
    };
    let res = run_update_with(
        &strs(&["--force", "--no-restart", "--json"]),
        None,
        &sys_for(&home, Some(&base_url)),
        &rt,
    )
    .await;
    assert_eq!(res.exit_code, 0, "{:?}", res.err);
    let doc: Value = serde_json::from_str(&res.out[0]).unwrap_or(Value::Null);
    assert_eq!(doc["updated"], true);
    assert_eq!(doc["service_restarted"], false);
    assert!(!marker_file.exists());
    assert!(
        !fs::symlink_metadata(&link)
            .unwrap_or_else(|e| panic!("{e}"))
            .file_type()
            .is_symlink()
    );
    let link_out = crate::platform::command(&link)
        .arg("--version")
        .output()
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        String::from_utf8_lossy(&link_out.stdout).trim(),
        "superaligned 0.9.5"
    );
    let app_out = crate::platform::command(&app_bin)
        .arg("--version")
        .output()
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(
        String::from_utf8_lossy(&app_out.stdout).trim(),
        "superaligned 0.2.1-bundled"
    );

    let _ = fs::remove_dir_all(&root);
}

struct FakeRestartOps {
    state: (bool, bool, bool),
    calls: std::sync::Mutex<Vec<&'static str>>,
    installed: Option<String>,
    used: std::sync::Mutex<Option<String>>,
}

impl FakeRestartOps {
    fn new(state: (bool, bool, bool)) -> Self {
        Self {
            state,
            calls: std::sync::Mutex::new(Vec::new()),
            installed: None,
            used: std::sync::Mutex::new(None),
        }
    }

    fn record(&self, name: &'static str) {
        if let Ok(mut list) = self.calls.lock() {
            list.push(name);
        }
    }

    fn calls(&self) -> Vec<&'static str> {
        self.calls.lock().map(|g| g.clone()).unwrap_or_default()
    }
}

impl ServiceRestartOps for FakeRestartOps {
    fn detect_loaded(&self, _sys: &Sys) -> (bool, bool, bool) {
        self.state
    }

    fn installed_config(&self, _sys: &Sys) -> Option<String> {
        self.installed.clone()
    }

    async fn restart_worker_only(&self, _sys: &Sys) -> Result<(), String> {
        self.record("restart_worker_only");
        Ok(())
    }

    async fn install_cloud_worker(&self, _sys: &Sys) -> CommandResult {
        self.record("install_cloud_worker");
        CommandResult::ok(vec!["installed cloud worker".to_owned()])
    }

    async fn install_local_service(
        &self,
        _cfg: &superaligned_engine::service::config::Config,
        config_path: &str,
        _sys: &Sys,
    ) -> CommandResult {
        self.record("local_install");
        if let Ok(mut u) = self.used.lock() {
            *u = Some(config_path.to_owned());
        }
        CommandResult::ok(vec!["install".to_owned()])
    }
}

#[tokio::test]
async fn update_migrates_cloud_worker_only_host_without_local_server_config() {
    let root = temp_dir("cloud-mig");
    let home = root.join("home");
    fs::create_dir_all(&home).unwrap_or_else(|e| panic!("{e}"));
    let sys = sys_for(&home, None);

    crate::cloud::save(
        &sys.home,
        &crate::cloud::CloudProfile {
            url: "https://platform.superaligned.to".to_owned(),
            token: "tok_cloud_1".to_owned(),
            active: true,
            ..crate::cloud::CloudProfile::default()
        },
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let cloud_mig_ops = FakeRestartOps::new((false, true, true));
    let migrated = restart_service_with(None, &sys, &cloud_mig_ops).await;
    assert_eq!(migrated, ServiceRestart::Restarted);
    assert_eq!(cloud_mig_ops.calls(), vec!["install_cloud_worker"]);

    let cloud_normal_ops = FakeRestartOps::new((false, true, false));
    let restarted = restart_service_with(None, &sys, &cloud_normal_ops).await;
    assert_eq!(restarted, ServiceRestart::Restarted);
    assert_eq!(cloud_normal_ops.calls(), vec!["install_cloud_worker"]);

    crate::private_file::write_private(
        &home.join(".superaligned/config.toml").to_string_lossy(),
        "database_url = \"postgres://u@127.0.0.1:1/x\"\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let stopped_server_ops = FakeRestartOps::new((false, true, false));
    let restarted = restart_service_with(None, &sys, &stopped_server_ops).await;
    assert_eq!(restarted, ServiceRestart::Restarted);
    assert_eq!(stopped_server_ops.calls(), vec!["install_cloud_worker"]);

    let local_root = temp_dir("local-mig");
    let local_home = local_root.join("home");
    let sa_dir = local_home.join(".superaligned");
    fs::create_dir_all(&sa_dir).unwrap_or_else(|e| panic!("{e}"));
    crate::private_file::write_private(
        &sa_dir.join("config.toml").to_string_lossy(),
        "database_url = \"postgres://u@127.0.0.1:1/x\"\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    let local_sys = sys_for(&local_home, None);
    let local_mig_ops = FakeRestartOps::new((false, true, true));
    let local_res = restart_service_with(None, &local_sys, &local_mig_ops).await;
    assert_eq!(local_res, ServiceRestart::Restarted);
    assert_eq!(local_mig_ops.calls(), vec!["local_install"]);

    let local_normal_ops = FakeRestartOps::new((true, true, false));
    let reinstalled = restart_service_with(None, &local_sys, &local_normal_ops).await;
    assert_eq!(reinstalled, ServiceRestart::Restarted);
    assert_eq!(local_normal_ops.calls(), vec!["local_install"]);

    let worker_only_ops = FakeRestartOps::new((false, true, false));
    let worker_only = restart_service_with(None, &local_sys, &worker_only_ops).await;
    assert_eq!(worker_only, ServiceRestart::Restarted);
    assert_eq!(worker_only_ops.calls(), vec!["restart_worker_only"]);

    let _ = fs::remove_dir_all(&root);
    let _ = fs::remove_dir_all(&local_root);
}

#[tokio::test]
async fn update_reinstalls_the_service_with_its_installed_config() {
    let root = temp_dir("unit-cfg");
    let home = root.join("home");
    let cwd = root.join("cwd");
    fs::create_dir_all(&cwd).unwrap_or_else(|e| panic!("{e}"));
    fs::create_dir_all(&home).unwrap_or_else(|e| panic!("{e}"));
    let body = "database_url = \"postgres://u@127.0.0.1:1/x\"\n";
    let custom = root.join("custom.toml").to_string_lossy().into_owned();
    crate::private_file::write_private(&custom, body).unwrap_or_else(|e| panic!("{e}"));
    crate::private_file::write_private(&cwd.join("config.toml").to_string_lossy(), body)
        .unwrap_or_else(|e| panic!("{e}"));
    let mut sys = sys_for(&home, None);
    sys.cwd = cwd.to_string_lossy().into_owned();

    let mut ops = FakeRestartOps::new((true, false, false));
    ops.installed = Some(custom.clone());
    let res = restart_service_with(None, &sys, &ops).await;
    assert_eq!(res, ServiceRestart::Restarted);
    assert_eq!(ops.used.lock().ok().and_then(|u| u.clone()), Some(custom));

    fs::remove_file(cwd.join("config.toml")).unwrap_or_else(|e| panic!("{e}"));
    let home_cfg = superaligned_engine::core::compat::home_config(&sys.home);
    fs::create_dir_all(home.join(".superaligned")).unwrap_or_else(|e| panic!("{e}"));
    crate::private_file::write_private(&home_cfg, body).unwrap_or_else(|e| panic!("{e}"));
    let bare = FakeRestartOps::new((true, false, false));
    let res = restart_service_with(None, &sys, &bare).await;
    assert_eq!(res, ServiceRestart::Restarted);
    assert_eq!(
        bare.used.lock().ok().and_then(|u| u.clone()),
        Some(home_cfg)
    );

    let _ = fs::remove_dir_all(&root);
}

#[tokio::test]
async fn update_restart_does_not_install_cloud_worker_when_cloud_inactive() {
    let root = temp_dir("cloud-inactive");
    let home = root.join("home");
    fs::create_dir_all(&home).unwrap_or_else(|e| panic!("{e}"));
    let sys = sys_for(&home, None);
    crate::cloud::save(
        &sys.home,
        &crate::cloud::CloudProfile {
            url: "https://platform.superaligned.to".to_owned(),
            token: "tok_cloud_1".to_owned(),
            active: false,
            ..crate::cloud::CloudProfile::default()
        },
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let ops = FakeRestartOps::new((false, true, false));
    let res = restart_service_with(None, &sys, &ops).await;
    assert_eq!(res, ServiceRestart::Restarted);
    assert_eq!(ops.calls(), vec!["restart_worker_only"]);

    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[tokio::test]
async fn update_refreshes_stale_rules_opencode_plugin_and_servers_json() {
    let root = temp_dir("refresh-all");
    let home = root.join("home");
    let bin_dir = root.join("bin");
    fs::create_dir_all(&home).unwrap_or_else(|e| panic!("{e}"));
    fs::create_dir_all(&bin_dir).unwrap_or_else(|e| panic!("{e}"));

    let main_bin = bin_dir.join("superaligned");
    write_exec_script(&main_bin, "#!/bin/sh\necho \"superaligned 0.2.1\"\n");

    let target = host_target();
    let (os, arch) = host_os_arch();
    let archive_name = format!("superaligned-{target}.tar.gz");
    let (archive_bytes, archive_sha) = make_release_archive(&root, "0.9.6", false);
    let manifest = json!({
        "version": "0.9.6",
        "tag": "v0.9.6",
        "assets": {
            target: { "file": archive_name, "sha256": archive_sha }
        }
    })
    .to_string();
    let mut routes = HashMap::new();
    routes.insert(
        "/latest.json".to_owned(),
        (200, "application/json", manifest.into_bytes()),
    );
    routes.insert(
        format!("/{archive_name}"),
        (200, "application/gzip", archive_bytes),
    );
    let base_url = start_bytes_server(routes).await;
    let sys = sys_for(&home, Some(&base_url));
    let hook_env = crate::commands::hook::hook_env_from_sys(&sys);

    let stale = format!(
        "{}\n\n# Superaligned Memory\n\n- Call `recall` (pass `workspace`) when entering an unfamiliar area.\n",
        crate::harness::instructions::MANAGED_HEADER
    );
    let claude_rule = home.join(".claude/rules/superaligned.md");
    let ag_manifest = home.join(".gemini/config/plugins/superaligned/plugin.json");
    let ag_rule = home.join(".gemini/config/plugins/superaligned/rules/AGENTS.md");
    let codex_agents = home.join(".codex/AGENTS.md");
    let oc_rule = home.join(".config/opencode/rules/superaligned.md");
    let oc_cfg = home.join(".config/opencode/opencode.json");
    let oc_plugin = home.join(".config/opencode/plugins/aclp.js");
    let custom_roo = home.join(".roo/rules/superaligned.md");

    for p in [
        &claude_rule,
        &ag_manifest,
        &ag_rule,
        &codex_agents,
        &oc_rule,
        &oc_cfg,
        &oc_plugin,
        &custom_roo,
    ] {
        fs::create_dir_all(p.parent().unwrap_or(&home)).unwrap_or_else(|e| panic!("{e}"));
    }

    fs::write(&claude_rule, &stale).unwrap_or_else(|e| panic!("{e}"));
    fs::write(
        &ag_manifest,
        "{\n  \"name\": \"superaligned\",\n  \"version\": \"0.0.1\"\n}\n",
    )
    .unwrap_or_else(|e| panic!("{e}"));
    fs::write(&ag_rule, &stale).unwrap_or_else(|e| panic!("{e}"));
    fs::write(
        &codex_agents,
        format!(
            "# User Rules\n\n{}\n{stale}{}\n\n# Tail\n",
            crate::harness::instructions::FENCE_START,
            crate::harness::instructions::FENCE_END
        ),
    )
    .unwrap_or_else(|e| panic!("{e}"));
    fs::write(&oc_rule, &stale).unwrap_or_else(|e| panic!("{e}"));
    let oc_cfg_raw = "{\n  // untouched\n  \"model\": \"local\"\n}\n";
    fs::write(&oc_cfg, oc_cfg_raw).unwrap_or_else(|e| panic!("{e}"));

    let cur_oc =
        aclp_hooks::adapters::plugins::opencode_plugin_file(&aclp_hooks::HookRuntime::stable(
            hook_env.hook_binary_path().to_string_lossy().into_owned(),
            crate::install_paths::mcp_binary_path(),
        ));
    let (oc_head, _) = cur_oc
        .split_once("export default")
        .unwrap_or_else(|| panic!("expected export default"));
    fs::write(&oc_plugin, format!("{oc_head}export default {{}};\n"))
        .unwrap_or_else(|e| panic!("{e}"));
    fs::write(&custom_roo, "# Custom user file\n").unwrap_or_else(|e| panic!("{e}"));

    aclp_hooks::add_server(
        &hook_env,
        aclp_hooks::ServerEntry {
            name: "superaligned".to_owned(),
            endpoint: "http://127.0.0.1:8788/aclp".to_owned(),
            harnesses: aclp_hooks::HarnessScope::Only(vec![aclp_hooks::HarnessId::Opencode]),
            events: vec!["session.started".to_owned()],
            requests: vec!["session.started".to_owned()],
            auth: aclp_hooks::ServerAuth::None,
            on_error: None,
        },
    )
    .unwrap_or_else(|e| panic!("{e}"));
    aclp_hooks::add_server(
        &hook_env,
        aclp_hooks::ServerEntry {
            name: "unrelated".to_owned(),
            endpoint: "http://127.0.0.1:9001/aclp".to_owned(),
            harnesses: aclp_hooks::HarnessScope::All,
            events: vec!["session.started".to_owned()],
            requests: vec![],
            auth: aclp_hooks::ServerAuth::None,
            on_error: None,
        },
    )
    .unwrap_or_else(|e| panic!("{e}"));

    let rt = UpdateRuntime {
        current_version: "0.2.1".to_owned(),
        exe: main_bin.clone(),
        os,
        arch,
        github_api_url: format!("{base_url}/api"),
        windows_rename_dance: false,
        service_hook: ServiceHook::Stub(|| ServiceRestart::NotLoaded),
    };

    let res = run_update_with(&strs(&["--no-restart", "--json"]), None, &sys, &rt).await;
    assert_eq!(res.exit_code, 0, "{:?}", res.err);
    let doc: Value = serde_json::from_str(&res.out[0]).unwrap_or(Value::Null);
    let refreshed = doc["refreshed"]
        .as_array()
        .map(|items| items.iter().filter_map(Value::as_str).collect::<Vec<_>>())
        .unwrap_or_default();
    assert!(
        refreshed.iter().any(|l| l.contains("claude-code")),
        "{refreshed:?}"
    );
    assert!(
        refreshed.iter().any(|l| l.contains("antigravity")),
        "{refreshed:?}"
    );
    assert!(
        refreshed.iter().any(|l| l.contains("codex")),
        "{refreshed:?}"
    );
    assert!(
        refreshed.iter().any(|l| l.contains("opencode")),
        "{refreshed:?}"
    );
    assert!(
        refreshed
            .iter()
            .any(|l| l.contains("aclp server (superaligned)")),
        "{refreshed:?}"
    );
    let warning = doc["warning"].as_str().unwrap_or("");
    assert!(warning.contains("roo-code"), "{warning}");

    for p in [&claude_rule, &ag_rule, &codex_agents, &oc_rule] {
        let body = fs::read_to_string(p).unwrap_or_default();
        assert!(
            !body.contains("pass `workspace`"),
            "{}: {body}",
            p.display()
        );
        assert!(body.contains("pass the repository name as `project`"));
    }
    let codex_body = fs::read_to_string(&codex_agents).unwrap_or_default();
    assert!(codex_body.starts_with("# User Rules\n\n"));
    assert!(codex_body.ends_with("\n\n# Tail\n"));
    assert_eq!(fs::read_to_string(&oc_cfg).unwrap_or_default(), oc_cfg_raw);
    assert_eq!(fs::read_to_string(&oc_plugin).unwrap_or_default(), cur_oc);
    assert_eq!(
        fs::read_to_string(&custom_roo).unwrap_or_default(),
        "# Custom user file\n"
    );
    let sa_srv = aclp_hooks::find_server(&hook_env, "superaligned")
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("expected superaligned server"));
    assert!(sa_srv.events.contains(&"workspace.changed".to_owned()));
    let unrelated = aclp_hooks::find_server(&hook_env, "unrelated")
        .unwrap_or_else(|e| panic!("{e}"))
        .unwrap_or_else(|| panic!("expected unrelated server"));
    assert_eq!(unrelated.events, vec!["session.started".to_owned()]);

    let again = run_update_with(&strs(&["--force", "--no-restart"]), None, &sys, &rt).await;
    assert_eq!(again.exit_code, 0, "{:?}", again.err);
    assert!(
        !again.out.iter().any(|l| l.starts_with("refreshed ")),
        "{:?}",
        again.out
    );
    assert!(
        again.err.iter().any(|w| w.contains("roo-code")),
        "{:?}",
        again.err
    );

    let _ = fs::remove_dir_all(&root);
}

#[cfg(unix)]
#[tokio::test]
async fn update_uses_newly_installed_binary_for_refresh_only() {
    let root = temp_dir("refresh-new-bin");
    let home = root.join("home");
    let bin_dir = root.join("bin");
    fs::create_dir_all(&home).unwrap_or_else(|e| panic!("{e}"));
    fs::create_dir_all(&bin_dir).unwrap_or_else(|e| panic!("{e}"));

    let main_bin = bin_dir.join("superaligned");
    write_exec_script(&main_bin, "#!/bin/sh\necho \"superaligned 0.2.1\"\n");

    let stage = root.join("stage-new");
    fs::create_dir_all(&stage).unwrap_or_else(|e| panic!("{e}"));
    write_exec_script(
        &stage.join("superaligned"),
        "#!/bin/sh\nif [ \"$1\" = \"update\" ] && [ \"$2\" = \"--refresh-only\" ] && [ \"$3\" = \"--json\" ]; then\n  echo '{\"refreshed\":[\"instructions (new-bin): /tmp/new\"],\"warnings\":[\"warning: from new binary\"]}'\n  exit 0\nfi\necho \"superaligned 0.9.7\"\n",
    );
    write_exec_script(
        &stage.join("superaligned-worker"),
        "#!/bin/sh\necho \"superaligned-worker 0.9.7\"\n",
    );
    write_exec_script(
        &stage.join("aclp-hook"),
        "#!/bin/sh\necho \"aclp-hook 0.9.7\"\n",
    );
    let archive = root.join("new-bin.tar.gz");
    let status = crate::platform::command("tar")
        .arg("-czf")
        .arg(&archive)
        .arg("-C")
        .arg(&stage)
        .arg("superaligned")
        .arg("superaligned-worker")
        .arg("aclp-hook")
        .status()
        .unwrap_or_else(|e| panic!("{e}"));
    assert!(status.success());
    let archive_sha = sha256_file(&archive).unwrap_or_else(|e| panic!("{e}"));
    let archive_bytes = fs::read(&archive).unwrap_or_else(|e| panic!("{e}"));

    let target = host_target();
    let (os, arch) = host_os_arch();
    let archive_name = format!("superaligned-{target}.tar.gz");
    let manifest = json!({
        "version": "0.9.7",
        "tag": "v0.9.7",
        "assets": {
            target: { "file": archive_name, "sha256": archive_sha }
        }
    })
    .to_string();
    let mut routes = HashMap::new();
    routes.insert(
        "/latest.json".to_owned(),
        (200, "application/json", manifest.into_bytes()),
    );
    routes.insert(
        format!("/{archive_name}"),
        (200, "application/gzip", archive_bytes),
    );
    let base_url = start_bytes_server(routes).await;
    let sys = sys_for(&home, Some(&base_url));

    let stale = format!(
        "{}\n\n- Call `recall` (pass `workspace`).\n",
        crate::harness::instructions::MANAGED_HEADER
    );
    let claude_rule = home.join(".claude/rules/superaligned.md");
    fs::create_dir_all(claude_rule.parent().unwrap_or(&home)).unwrap_or_else(|e| panic!("{e}"));
    fs::write(&claude_rule, &stale).unwrap_or_else(|e| panic!("{e}"));

    let rt = UpdateRuntime {
        current_version: "0.2.1".to_owned(),
        exe: main_bin,
        os,
        arch,
        github_api_url: format!("{base_url}/api"),
        windows_rename_dance: false,
        service_hook: ServiceHook::Stub(|| ServiceRestart::NotLoaded),
    };

    let res = run_update_with(&strs(&["--no-restart", "--json"]), None, &sys, &rt).await;
    assert_eq!(res.exit_code, 0, "{:?}", res.err);
    let doc: Value = serde_json::from_str(&res.out[0]).unwrap_or(Value::Null);
    assert_eq!(
        doc["refreshed"],
        json!(["instructions (new-bin): /tmp/new"])
    );
    assert_eq!(doc["warning"], json!("warning: from new binary"));
    assert_eq!(fs::read_to_string(&claude_rule).unwrap_or_default(), stale);

    let direct = run_refresh_only(&sys, true);
    assert_eq!(direct.exit_code, 0, "{:?}", direct.err);
    let direct_doc: Value = serde_json::from_str(&direct.out[0]).unwrap_or(Value::Null);
    assert!(
        direct_doc["refreshed"].as_array().is_some_and(|a| a
            .iter()
            .any(|v| v.as_str().is_some_and(|s| s.contains("claude-code")))),
        "{direct_doc}"
    );
    assert!(
        fs::read_to_string(&claude_rule)
            .unwrap_or_default()
            .contains("pass the repository name as `project`")
    );

    let _ = fs::remove_dir_all(&root);
}
