use std::path::{Path, PathBuf};
use std::process::Command;

const BINARIES: [&str; 2] = ["bfm", "memory"];

pub fn discover(
    configured: &str,
    home: Option<&Path>,
    path_env: &str,
    exists: &dyn Fn(&Path) -> bool,
) -> Option<PathBuf> {
    if !configured.is_empty() {
        let p = PathBuf::from(configured);

        return exists(&p).then_some(p);
    }

    let local = home.map(|h| h.join(".local").join("bin"));

    if let Some(p) = BINARIES
        .iter()
        .filter_map(|n| local.as_ref().map(|d| d.join(n)))
        .find(|p| exists(p))
    {
        return Some(p);
    }

    BINARIES
        .iter()
        .flat_map(|n| std::env::split_paths(path_env).map(move |dir| dir.join(n)))
        .find(|p| exists(p))
}

pub fn find(configured: &str) -> Option<PathBuf> {
    let home = std::env::var_os("HOME").map(PathBuf::from);
    let path_env = std::env::var("PATH").unwrap_or_default();

    discover(configured, home.as_deref(), &path_env, &|p| p.is_file())
}

fn run(bin: &Path, args: &[&str]) -> Result<(bool, String), String> {
    let mut cmd = Command::new(bin);

    cmd.args(args);

    if let Some(home) = std::env::var_os("HOME") {
        cmd.current_dir(home);
    }

    let out = cmd
        .output()
        .map_err(|e| format!("{}: {e}", bin.display()))?;
    let mut text = String::from_utf8_lossy(&out.stdout).into_owned();

    text.push_str(&String::from_utf8_lossy(&out.stderr));

    Ok((out.status.success(), text.trim().to_owned()))
}

pub fn start(configured: &str) -> Result<String, String> {
    let bin = find(configured).ok_or_else(|| {
        "the bfm binary was not found; install it or set memory_bin in desktop.toml".to_owned()
    })?;

    let (ok, text) = run(&bin, &["service", "restart"])?;

    if ok {
        return Ok(text);
    }

    let (ok, fallback) = run(&bin, &["start"])?;

    if ok {
        Ok(fallback)
    } else {
        Err(format!("{text}\n{fallback}").trim().to_owned())
    }
}

pub fn probe(configured: &str) -> Result<String, String> {
    let bin = find(configured).ok_or_else(|| "the bfm binary was not found".to_owned())?;

    run(&bin, &["doctor", "--probe-hooks"]).map(|(_, text)| text)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn only(paths: &'static [&'static str]) -> impl Fn(&Path) -> bool {
        move |p| paths.iter().any(|x| Path::new(x) == p)
    }

    #[test]
    fn a_configured_path_wins_when_it_exists() {
        let found = discover(
            "/opt/m/memory",
            Some(Path::new("/h")),
            "/usr/bin",
            &only(&["/opt/m/memory", "/h/.local/bin/memory"]),
        );

        assert_eq!(found, Some(PathBuf::from("/opt/m/memory")));
    }

    #[test]
    fn a_configured_path_that_is_missing_is_not_silently_replaced() {
        let found = discover(
            "/opt/m/memory",
            Some(Path::new("/h")),
            "/usr/bin",
            &only(&["/h/.local/bin/memory"]),
        );

        assert_eq!(found, None);
    }

    #[test]
    fn the_local_bin_comes_before_path() {
        let found = discover(
            "",
            Some(Path::new("/h")),
            "/usr/bin:/opt/bin",
            &only(&["/opt/bin/memory", "/h/.local/bin/memory"]),
        );

        assert_eq!(found, Some(PathBuf::from("/h/.local/bin/memory")));
    }

    #[test]
    fn path_is_searched_in_order() {
        let found = discover("", None, "/a:/b", &only(&["/b/memory", "/a/memory"]));

        assert_eq!(found, Some(PathBuf::from("/a/memory")));
    }

    #[test]
    fn bfm_comes_before_the_memory_alias_in_each_place() {
        let h = Some(Path::new("/h"));

        assert_eq!(
            discover(
                "",
                h,
                "/usr/bin",
                &only(&["/h/.local/bin/memory", "/h/.local/bin/bfm"])
            ),
            Some(PathBuf::from("/h/.local/bin/bfm"))
        );
        assert_eq!(
            discover("", h, "/a:/b", &only(&["/a/memory", "/b/bfm"])),
            Some(PathBuf::from("/b/bfm"))
        );
        assert_eq!(
            discover("", h, "/a", &only(&["/a/memory"])),
            Some(PathBuf::from("/a/memory"))
        );
    }

    #[test]
    fn nothing_found_is_none() {
        assert_eq!(discover("", Some(Path::new("/h")), "/a", &only(&[])), None);
    }
}
