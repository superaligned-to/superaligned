use std::path::Path;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Host {
    pub os: String,
    pub arch: String,
    pub gnu: bool,
    pub glibc: Option<(u32, u32)>,
    pub macos: Option<u32>,
}

pub const MIN_MACOS: u32 = 15;
pub const MIN_GLIBC: (u32, u32) = (2, 35);

#[must_use]
pub fn host() -> Host {
    let os = std::env::consts::OS.to_owned();
    let macos = if os == "macos" {
        crate::platform::command("sw_vers")
            .arg("-productVersion")
            .output()
            .ok()
            .and_then(|o| macos_major(&String::from_utf8_lossy(&o.stdout)))
    } else {
        None
    };
    let gnu = os == "linux" && has_glibc_loader(Path::new("/"));
    let glibc = if gnu {
        crate::platform::command("getconf")
            .arg("GNU_LIBC_VERSION")
            .output()
            .ok()
            .and_then(|o| glibc_version(&String::from_utf8_lossy(&o.stdout)))
    } else {
        None
    };
    Host {
        gnu,
        glibc,
        os,
        arch: std::env::consts::ARCH.to_owned(),
        macos,
    }
}

#[must_use]
pub fn macos_major(v: &str) -> Option<u32> {
    v.trim().split('.').next()?.parse().ok()
}

#[must_use]
pub fn glibc_version(v: &str) -> Option<(u32, u32)> {
    let (major, rest) = v.trim().strip_prefix("glibc ")?.split_once('.')?;
    Some((major.parse().ok()?, rest.split('.').next()?.parse().ok()?))
}

#[must_use]
pub fn has_glibc_loader(root: &Path) -> bool {
    let Ok(dirs) = std::fs::read_dir(root) else {
        return false;
    };
    dirs.flatten()
        .filter(|d| d.file_name().to_string_lossy().starts_with("lib"))
        .filter_map(|d| std::fs::read_dir(d.path()).ok())
        .flat_map(|it| it.flatten())
        .any(|f| {
            let n = f.file_name();
            let n = n.to_string_lossy();
            n.starts_with("ld-linux-") && n.contains(".so")
        })
}

pub fn target(h: &Host) -> Result<&'static str, String> {
    let arch = match h.arch.as_str() {
        "aarch64" => "aarch64",
        "x86_64" => "x86_64",
        a => {
            return Err(format!(
                "local PostgreSQL has no build for the {a} architecture"
            ));
        }
    };
    match h.os.as_str() {
        "macos" => {
            let v = h.macos.unwrap_or(0);
            if v < MIN_MACOS {
                return Err(format!(
                    "local PostgreSQL needs macOS {MIN_MACOS} or newer (this Mac reports {}); pass --docker, --database-url <url>, or --cloud",
                    h.macos
                        .map_or_else(|| "an unknown version".to_owned(), |v| v.to_string())
                ));
            }
            Ok(if arch == "aarch64" {
                "aarch64-apple-darwin"
            } else {
                "x86_64-apple-darwin"
            })
        }
        "linux" if h.gnu && h.glibc.is_some_and(|v| v < MIN_GLIBC) => {
            let (major, minor) = h.glibc.unwrap_or_default();
            Err(format!(
                "local PostgreSQL needs glibc {}.{} or newer, as in Ubuntu 22.04 or Debian 12 (this system has {major}.{minor}); pass --docker, --database-url <url>, or --cloud",
                MIN_GLIBC.0, MIN_GLIBC.1
            ))
        }
        "linux" => Ok(match (arch, h.gnu) {
            ("aarch64", true) => "aarch64-unknown-linux-gnu",
            ("aarch64", false) => "aarch64-unknown-linux-musl",
            (_, true) => "x86_64-unknown-linux-gnu",
            (_, false) => "x86_64-unknown-linux-musl",
        }),
        "windows" => Ok("x86_64-pc-windows-msvc"),
        os => Err(format!("local PostgreSQL is not supported on {os}")),
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn h(os: &str, arch: &str, gnu: bool, macos: Option<u32>) -> Host {
        Host {
            os: os.to_owned(),
            arch: arch.to_owned(),
            gnu,
            glibc: None,
            macos,
        }
    }

    #[test]
    fn the_target_follows_the_host_not_the_build() {
        let cases = [
            (
                h("macos", "aarch64", false, Some(15)),
                Ok("aarch64-apple-darwin"),
            ),
            (
                h("macos", "x86_64", false, Some(26)),
                Ok("x86_64-apple-darwin"),
            ),
            (
                h("linux", "x86_64", true, None),
                Ok("x86_64-unknown-linux-gnu"),
            ),
            (
                h("linux", "x86_64", false, None),
                Ok("x86_64-unknown-linux-musl"),
            ),
            (
                h("linux", "aarch64", true, None),
                Ok("aarch64-unknown-linux-gnu"),
            ),
            (
                h("linux", "aarch64", false, None),
                Ok("aarch64-unknown-linux-musl"),
            ),
            (
                h("windows", "x86_64", false, None),
                Ok("x86_64-pc-windows-msvc"),
            ),
            (
                h("windows", "aarch64", false, None),
                Ok("x86_64-pc-windows-msvc"),
            ),
        ];
        for (host, want) in cases {
            assert_eq!(
                target(&host),
                want.map_err(|e: &str| e.to_owned()),
                "{host:?}"
            );
        }
        for t in cases_targets() {
            assert!(super::super::pins::pin(t).is_some(), "{t} has no pin");
        }
    }

    fn cases_targets() -> [&'static str; 7] {
        [
            "aarch64-apple-darwin",
            "x86_64-apple-darwin",
            "x86_64-unknown-linux-gnu",
            "x86_64-unknown-linux-musl",
            "aarch64-unknown-linux-gnu",
            "aarch64-unknown-linux-musl",
            "x86_64-pc-windows-msvc",
        ]
    }

    #[test]
    fn an_old_mac_or_unknown_platform_is_refused() {
        for (arch, ver) in [("aarch64", 13), ("x86_64", 13), ("aarch64", 14)] {
            let e = target(&h("macos", arch, false, Some(ver)))
                .err()
                .unwrap_or_default();
            assert!(
                e.contains("macOS 15 or newer")
                    && e.contains(&format!("reports {ver}"))
                    && e.contains("--docker")
                    && e.contains("--database-url")
                    && e.contains("--cloud"),
                "{e}"
            );
        }
        assert!(
            target(&h("macos", "aarch64", false, None))
                .err()
                .unwrap_or_default()
                .contains("unknown")
        );
        assert!(target(&h("windows", "x86", false, None)).is_err());
        assert!(target(&h("linux", "riscv64", true, None)).is_err());
        assert!(target(&h("freebsd", "x86_64", false, None)).is_err());
        assert_eq!(macos_major("15.7.1\n"), Some(15));
        assert_eq!(macos_major("26.5.2"), Some(26));
    }

    #[test]
    fn a_linux_with_an_old_glibc_is_refused() {
        let with = |v| Host {
            glibc: Some(v),
            ..h("linux", "x86_64", true, None)
        };
        let e = target(&with((2, 31))).err().unwrap_or_default();
        assert!(
            e.contains("glibc 2.35 or newer")
                && e.contains("has 2.31")
                && e.contains("--docker")
                && e.contains("--database-url")
                && e.contains("--cloud"),
            "{e}"
        );
        assert!(target(&with((2, 34))).is_err());
        for v in [(2, 35), (2, 36), (2, 41), (3, 0)] {
            assert_eq!(target(&with(v)), Ok("x86_64-unknown-linux-gnu"), "{v:?}");
        }
        assert_eq!(glibc_version("glibc 2.35\n"), Some((2, 35)));
        assert_eq!(glibc_version("glibc 2.36.1"), Some((2, 36)));
        assert_eq!(glibc_version(""), None);
    }

    #[test]
    fn a_glibc_loader_under_a_lib_dir_means_gnu() {
        let root = std::env::temp_dir().join(format!("nm-libc-{}", uuid::Uuid::new_v4()));
        let lib = root.join("lib64");
        let _ = std::fs::create_dir_all(&lib);
        assert!(!has_glibc_loader(&root));
        let _ = std::fs::write(lib.join("ld-musl-x86_64.so.1"), "");
        assert!(!has_glibc_loader(&root));
        let _ = std::fs::write(lib.join("ld-linux-x86-64.so.2"), "");
        assert!(has_glibc_loader(&root));
        let _ = std::fs::remove_dir_all(&root);
    }
}
