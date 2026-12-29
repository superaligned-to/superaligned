use std::fs;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use serde_json::Value;
use superaligned_engine::core::compat::env_value;
use tokio::io::AsyncWriteExt as _;

use crate::commands::update::managed_marker;
use crate::platform;
use crate::sys::Sys;

const PROGRAM: &str = "superaligned-desktop";
const NEEDED: [u64; 3] = [0, 2, 20];
const NOT_FOUND: &str = "Superaligned Desktop was not found. Install version 0.2.20 or newer, or give its path with --app.";
const NOT_AT_PATH: &str = "There is no Superaligned Desktop at the path given with --app.";
const APPIMAGE_CLOSED: &str = "Superaligned Desktop is an AppImage here. Open it and run this command again while it is open, or install the .deb or .rpm package.";
const APPIMAGE_NAMED: &str = "--app cannot use an AppImage. Open it and run this command again without --app while it is open, or install the .deb or .rpm package.";

#[derive(Debug, PartialEq, Eq)]
pub enum DesktopError {
    Unusable(String),
    Refused(String),
}

fn program_in(os: &str, path: &Path) -> PathBuf {
    if path.is_file() {
        return path.to_path_buf();
    }
    match os {
        "macos" => path.join("Contents").join("MacOS").join(PROGRAM),
        "windows" => path.join(format!("{PROGRAM}.exe")),
        _ => path.join(PROGRAM),
    }
}

fn usual_places(os: &str, app_dirs: &[PathBuf], local_data: Option<&str>) -> Vec<PathBuf> {
    match os {
        "macos" => app_dirs
            .iter()
            .map(|d| d.join("Superaligned.app"))
            .collect(),
        "windows" => local_data
            .map(|d| Path::new(d).join("Superaligned"))
            .into_iter()
            .collect(),
        _ => vec![PathBuf::from("/usr/bin")],
    }
}

fn in_appimage(path: &Path) -> bool {
    path.components().any(|c| {
        let name = c.as_os_str().to_string_lossy();
        name.starts_with(".mount_") || name.starts_with("appimage_extracted_")
    })
}

fn is_trusted_owner(owner: Option<u32>, me: Option<u32>) -> bool {
    owner.is_some_and(|uid| uid == 0 || me == Some(uid))
}

fn is_usable(bin: &Path, home: &Path) -> bool {
    let me = fs::metadata(home).ok().and_then(|m| platform::uid(&m));
    bin.is_file()
        && bin
            .ancestors()
            .take_while(|p| in_appimage(p))
            .all(|p| fs::symlink_metadata(p).is_ok_and(|m| is_trusted_owner(platform::uid(&m), me)))
}

fn locate(
    os: &str,
    app: Option<&Path>,
    managed: Option<&Path>,
    places: &[PathBuf],
    home: &Path,
) -> Result<PathBuf, &'static str> {
    if let Some(app) = app {
        if app
            .extension()
            .is_some_and(|e| e.eq_ignore_ascii_case("appimage"))
        {
            return Err(APPIMAGE_NAMED);
        }
        return Some(program_in(os, app))
            .filter(|bin| is_usable(bin, home))
            .ok_or(NOT_AT_PATH);
    }
    managed
        .into_iter()
        .chain(places.iter().map(PathBuf::as_path))
        .map(|p| program_in(os, p))
        .find(|bin| is_usable(bin, home))
        .ok_or(if managed.is_some_and(in_appimage) {
            APPIMAGE_CLOSED
        } else {
            NOT_FOUND
        })
}

fn number_at_end(bytes: &[u8]) -> Option<(&[u8], u64)> {
    let at = bytes
        .iter()
        .rposition(|b| !b.is_ascii_digit())
        .map_or(0, |i| i + 1);
    let n = std::str::from_utf8(&bytes[at..]).ok()?.parse().ok()?;
    Some((&bytes[..at], n))
}

fn version_at_end(bytes: &[u8]) -> Option<[u64; 3]> {
    let (rest, last) = number_at_end(bytes)?;
    let pre = rest
        .strip_suffix(b"-dev.")
        .or_else(|| rest.strip_suffix(b"-rc."));
    let (rest, patch) = pre.map_or(Some((rest, last)), number_at_end)?;
    let (rest, minor) = number_at_end(rest.strip_suffix(b".")?)?;
    let (_, major) = number_at_end(rest.strip_suffix(b".")?)?;
    Some([major, minor, patch])
}

fn starts_with_build(bytes: &[u8]) -> bool {
    let sha = bytes.iter().take_while(|b| b.is_ascii_hexdigit()).count();
    sha >= 10
        && bytes[sha..].strip_prefix(b".").is_some_and(|at| {
            at.get(..13)
                .is_some_and(|ms| ms.iter().all(u8::is_ascii_digit))
        })
}

fn version_in(program: &[u8]) -> Option<[u64; 3]> {
    program
        .iter()
        .enumerate()
        .filter(|(i, b)| **b == b'+' && starts_with_build(&program[i + 1..]))
        .filter_map(|(i, _)| version_at_end(&program[..i]))
        .min()
}

fn check_version(bin: &Path) -> Result<(), String> {
    let at = bin.display();
    let program = fs::read(bin).map_err(|e| format!("could not read {at}: {e}"))?;
    match version_in(&program) {
        Some(found) if found >= NEEDED => Ok(()),
        Some([major, minor, patch]) => Err(format!(
            "Superaligned Desktop {major}.{minor}.{patch} at {at} is too old. This command needs 0.2.20 or newer."
        )),
        None => Err(format!(
            "The program at {at} does not say which version it is. This command needs Superaligned Desktop 0.2.20 or newer."
        )),
    }
}

pub fn find(app: Option<&str>, sys: &Sys) -> Result<PathBuf, DesktopError> {
    let os = std::env::consts::OS;
    let app = app.map(|p| Path::new(&sys.cwd).join(p));
    let managed = managed_marker(&sys.home)
        .and_then(|m| m.app_path)
        .filter(|p| !p.is_empty())
        .map(PathBuf::from);
    let places = usual_places(
        os,
        &platform::app_dirs(&sys.home),
        env_value(&sys.env, "LOCALAPPDATA").as_deref(),
    );
    let bin = locate(
        os,
        app.as_deref(),
        managed.as_deref(),
        &places,
        Path::new(&sys.home),
    )
    .map_err(|e| DesktopError::Unusable(e.to_owned()))?;
    check_version(&bin).map_err(DesktopError::Unusable)?;
    Ok(bin)
}

pub async fn ask(bin: &Path, req: &Value, limit: Duration) -> Result<Value, DesktopError> {
    let mut child = platform::tokio_command(bin)
        .arg("provider")
        .stdin(Stdio::piped())
        .stdout(Stdio::piped())
        .stderr(Stdio::null())
        .kill_on_drop(true)
        .spawn()
        .map_err(|e| DesktopError::Unusable(format!("could not start {}: {e}", bin.display())))?;
    let answer = async move {
        if let Some(mut stdin) = child.stdin.take() {
            let _ = stdin.write_all(req.to_string().as_bytes()).await;
            let _ = stdin.shutdown().await;
        }
        child.wait_with_output().await
    };
    let res = tokio::select! {
        biased;
        Ok(()) = tokio::signal::ctrl_c() => {
            return Err(DesktopError::Refused("Stopped.".to_owned()));
        }
        () = tokio::time::sleep(limit) => {
            return Err(DesktopError::Refused(format!(
                "Superaligned Desktop did not answer within {} seconds.",
                limit.as_secs()
            )));
        }
        res = answer => res,
    };
    let answer: Value = res
        .ok()
        .and_then(|out| serde_json::from_slice(&out.stdout).ok())
        .unwrap_or_default();
    match (answer.get("ok"), answer.get("err").and_then(Value::as_str)) {
        (Some(ok), _) => Ok(ok.clone()),
        (None, Some(err)) => Err(DesktopError::Refused(err.to_owned())),
        (None, None) => Err(DesktopError::Refused(
            "Superaligned Desktop gave an answer that cannot be read.".to_owned(),
        )),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_smallest_build_number_in_the_program_counts() {
        let old = b"9releasex86_640.2.19+9a349728eb.1798566907457\0started0.2.19+9a349728eb.17985669074570.2.19\0";
        assert_eq!(version_in(old), Some([0, 2, 19]));
        for (text, want) in [
            ("0.2.20+9a349728eb.1798566907457", Some([0, 2, 20])),
            ("a0.2.20-rc.1+9a349728eb.1798566907457", Some([0, 2, 20])),
            ("0.2.20-dev.4517+9a349728eb.1798566907457", Some([0, 2, 20])),
            ("0.2.20-beta.1+9a349728eb.1798566907457", None),
            ("0.2.20+9a349728e.1798566907457", None),
            ("0.2.20+9a349728eb.179856690745", None),
            ("0.2.20+9a349728eb", None),
            ("2.20+9a349728eb.1798566907457", None),
            ("0.2.20", None),
            ("", None),
        ] {
            assert_eq!(version_in(text.as_bytes()), want, "{text}");
        }
        assert!([0, 2, 20] >= NEEDED && [0, 2, 19] < NEEDED && [1, 0, 0] > NEEDED);
    }

    #[test]
    fn every_system_has_its_place_and_its_program() {
        let bin = |os: &str, apps: &[PathBuf], local: Option<&str>| -> Vec<PathBuf> {
            usual_places(os, apps, local)
                .iter()
                .map(|p| program_in(os, p))
                .collect()
        };
        let apps = [PathBuf::from("/none/a"), PathBuf::from("/none/b")];
        assert_eq!(
            bin("macos", &apps, None),
            [
                PathBuf::from("/none/a/Superaligned.app/Contents/MacOS/superaligned-desktop"),
                PathBuf::from("/none/b/Superaligned.app/Contents/MacOS/superaligned-desktop"),
            ]
        );
        assert_eq!(
            bin("windows", &[], Some("/none/local")),
            [PathBuf::from(
                "/none/local/Superaligned/superaligned-desktop.exe"
            )]
        );
        assert!(bin("windows", &[], None).is_empty());
        assert_eq!(
            usual_places("linux", &[], None),
            [PathBuf::from("/usr/bin")]
        );
        assert_eq!(
            program_in("linux", Path::new("/none")),
            PathBuf::from("/none/superaligned-desktop")
        );
    }

    #[test]
    fn only_root_and_the_owner_of_the_home_folder_are_trusted() {
        assert!(is_trusted_owner(Some(0), Some(1000)));
        assert!(is_trusted_owner(Some(1000), Some(1000)));
        assert!(!is_trusted_owner(Some(1001), Some(1000)));
        assert!(!is_trusted_owner(Some(1001), None));
        assert!(!is_trusted_owner(None, None));
    }

    #[cfg(unix)]
    mod unix {
        use super::*;
        use serde_json::json;

        fn temp() -> PathBuf {
            let dir = std::env::temp_dir().join(format!("sa-desktop-{}", uuid::Uuid::new_v4()));
            fs::create_dir_all(&dir).unwrap();
            dir
        }

        #[test]
        fn the_managed_app_comes_first_and_a_closed_appimage_is_named() {
            let home = temp();
            let program = |dir: &str| {
                let dir = home.join(dir);
                fs::create_dir_all(&dir).unwrap();
                fs::write(dir.join(PROGRAM), "").unwrap();
                dir
            };
            let (own, usual) = (program("own"), program("usual"));
            let mounted = program(".mount_Supera/usr/bin");
            let gone = home.join(".mount_Gone/usr/bin");
            let find = |app: Option<&Path>, managed: Option<&Path>, places: &[PathBuf]| {
                locate("linux", app, managed, places, &home)
            };
            let places = [home.join("none"), usual.clone()];
            assert_eq!(find(None, Some(&own), &places), Ok(own.join(PROGRAM)));
            assert_eq!(find(None, Some(&gone), &places), Ok(usual.join(PROGRAM)));
            assert_eq!(find(None, None, &places), Ok(usual.join(PROGRAM)));
            assert_eq!(find(None, Some(&gone), &[]), Err(APPIMAGE_CLOSED));
            assert_eq!(find(None, None, &[]), Err(NOT_FOUND));
            assert_eq!(find(None, Some(&mounted), &[]), Ok(mounted.join(PROGRAM)));

            let file = own.join(PROGRAM);
            assert_eq!(find(Some(&file), Some(&usual), &[]), Ok(file.clone()));
            assert_eq!(find(Some(&own), Some(&usual), &[]), Ok(file));
            assert_eq!(find(Some(&gone), Some(&own), &places), Err(NOT_AT_PATH));
            let image = home.join("Superaligned.AppImage");
            assert_eq!(find(Some(&image), Some(&own), &[]), Err(APPIMAGE_NAMED));

            if fs::metadata(&home).ok().and_then(|m| platform::uid(&m)) != Some(0) {
                let other = Path::new("/");
                assert!(is_usable(&own.join(PROGRAM), other));
                assert!(!is_usable(&mounted.join(PROGRAM), other));
            }
            fs::remove_dir_all(&home).unwrap();
        }

        #[tokio::test]
        async fn a_program_that_does_not_answer_is_stopped() {
            let dir = temp();
            let bin = dir.join(PROGRAM);
            fs::write(&bin, "#!/bin/sh\necho $$ > \"$0.pid\"\nexec sleep 60\n").unwrap();
            platform::set_mode(&bin, 0o755).unwrap();
            let res = ask(&bin, &json!({"op": "list"}), Duration::from_secs(2)).await;
            assert_eq!(
                res,
                Err(DesktopError::Refused(
                    "Superaligned Desktop did not answer within 2 seconds.".to_owned()
                ))
            );
            let pid = fs::read_to_string(dir.join(format!("{PROGRAM}.pid"))).unwrap();
            let is_running = || {
                platform::command("kill")
                    .args(["-0", pid.trim()])
                    .stderr(Stdio::null())
                    .status()
                    .is_ok_and(|s| s.success())
            };
            for _ in 0..100 {
                if !is_running() {
                    break;
                }
                tokio::time::sleep(Duration::from_millis(50)).await;
            }
            assert!(!is_running());
            fs::remove_dir_all(&dir).unwrap();
        }
    }
}
