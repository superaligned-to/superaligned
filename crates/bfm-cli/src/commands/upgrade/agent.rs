use std::path::Path;

use super::data;

use crate::commands::service::{
    LABEL, OLD_LABEL, SvcCtx, bootout_label, domain, loaded_as, old_plist_path, plist_path,
    render_plist, write_mode,
};
use crate::commands::systemd::{Linux, OLD_UNIT, UNIT, old_unit_path, render_unit, unit_path};
use crate::daemon::Ops;

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Old {
    pub exe: String,
    pub config: String,
    pub log: String,
    pub path: String,
}

fn unxml(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&amp;", "&")
}

fn strings_in(block: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut rest = block;
    while let Some(i) = rest.find("<string>") {
        let from = &rest[i + 8..];
        let Some(j) = from.find("</string>") else {
            break;
        };
        out.push(unxml(&from[..j]));
        rest = &from[j + 9..];
    }
    out
}

fn after_key<'a>(text: &'a str, key: &str) -> Option<&'a str> {
    let tag = format!("<key>{key}</key>");
    text.find(&tag).map(|i| &text[i + tag.len()..])
}

fn first_string(text: &str, key: &str) -> Option<String> {
    let rest = after_key(text, key)?;
    let end = rest.find("<key>").unwrap_or(rest.len());
    strings_in(&rest[..end]).into_iter().next()
}

pub fn parse_plist(text: &str) -> Option<Old> {
    let args_block = after_key(text, "ProgramArguments")?;
    let args = strings_in(&args_block[..args_block.find("</array>")?]);
    let at = args.iter().position(|a| a == "--config")?;
    Some(Old {
        exe: args.first()?.clone(),
        config: args.get(at + 1)?.clone(),
        log: first_string(text, "StandardOutPath")?,
        path: first_string(text, "PATH").unwrap_or_default(),
    })
}

fn split_quoted(s: &str) -> Vec<String> {
    let mut out = Vec::new();
    let mut cur = String::new();
    let mut quoted = false;
    let mut started = false;
    let mut it = s.chars().peekable();
    while let Some(c) = it.next() {
        match c {
            '"' => {
                quoted = !quoted;
                started = true;
            }
            '\\' if quoted => {
                if let Some(n) = it.next() {
                    cur.push(n);
                }
            }
            '%' if it.peek() == Some(&'%') => {
                it.next();
                cur.push('%');
                started = true;
            }
            c if c.is_whitespace() && !quoted => {
                if started {
                    out.push(std::mem::take(&mut cur));
                    started = false;
                }
            }
            c => {
                cur.push(c);
                started = true;
            }
        }
    }
    if started {
        out.push(cur);
    }
    out
}

pub fn parse_unit(text: &str) -> Option<Old> {
    let value = |k: &str| text.lines().find_map(|l| l.strip_prefix(k));
    let args = split_quoted(value("ExecStart=")?);
    let at = args.iter().position(|a| a == "--config")?;
    let env = value("Environment=").map(split_quoted).unwrap_or_default();
    Some(Old {
        exe: args.first()?.clone(),
        config: args.get(at + 1)?.clone(),
        log: value("StandardOutput=append:")?.replace("%%", "%"),
        path: env
            .iter()
            .find_map(|e| e.strip_prefix("PATH="))
            .unwrap_or_default()
            .to_owned(),
    })
}

pub fn moved(p: &str, old_dir: &str, new_dir: &str) -> String {
    match p.strip_prefix(old_dir) {
        Some(rest) if rest.is_empty() || rest.starts_with('/') => format!("{new_dir}{rest}"),
        _ => p.to_owned(),
    }
}

pub fn exe_for(old_exe: &str, cur_exe: &str, exists: &dyn Fn(&str) -> bool) -> String {
    let p = Path::new(old_exe);
    let sibling = p
        .file_name()
        .is_some_and(|n| n == "memory")
        .then(|| p.with_file_name("bfm").to_string_lossy().into_owned())
        .filter(|s| exists(s));
    sibling.unwrap_or_else(|| cur_exe.to_owned())
}

fn shifted(old: &Old, cur_exe: &str, old_dir: &str, new_dir: &str) -> Old {
    Old {
        exe: exe_for(&old.exe, cur_exe, &|p| Path::new(p).is_file()),
        config: moved(&old.config, old_dir, new_dir),
        log: moved(&old.log, old_dir, new_dir),
        path: old.path.clone(),
    }
}

pub struct Dirs<'a> {
    pub old: &'a str,
    pub new: &'a str,
    pub exe: &'a str,
}

fn plist_backup(dir: &str) -> String {
    format!("{dir}/upgrade-backup/{OLD_LABEL}.plist")
}

pub fn describe_launchd(home: &str) -> Vec<String> {
    let (old, new) = (old_plist_path(home), plist_path(home));
    match (Path::new(&old).exists(), Path::new(&new).exists()) {
        (false, _) => vec!["launchd: no earlier agent, nothing to do".to_owned()],
        (true, have_new) => vec![
            format!(
                "launchd: bootout {OLD_LABEL}, {} {LABEL} at {new}, remove {old}",
                if have_new { "keep" } else { "write" }
            ),
            format!(
                "launchd: undo with: launchctl bootout gui/$(id -u)/{LABEL}; rm {new}; launchctl bootstrap gui/$(id -u) {old} (after copying {} back to {old})",
                plist_backup(&data::new_dir(home).to_string_lossy())
            ),
        ],
    }
}

pub async fn quiesce<O: Ops>(c: &SvcCtx<'_, O>) -> Result<bool, String> {
    let loaded = loaded_as(c, OLD_LABEL);
    if loaded && !bootout_label(c, OLD_LABEL).await {
        return Err(format!("{OLD_LABEL} did not unload in time"));
    }
    Ok(loaded)
}

pub async fn finish<O: Ops>(
    c: &SvcCtx<'_, O>,
    d: &Dirs<'_>,
    was_loaded: bool,
) -> Result<Vec<String>, String> {
    let (old_path, new_path) = (old_plist_path(&c.home), plist_path(&c.home));
    let Ok(text) = std::fs::read_to_string(&old_path) else {
        return Ok(vec!["launchd: no earlier agent, nothing to do".to_owned()]);
    };
    let mut out = Vec::new();
    if !Path::new(&new_path).exists() {
        let old = parse_plist(&text)
            .ok_or_else(|| format!("{old_path} has no `serve --config` command to carry over"))?;
        let n = shifted(&old, d.exe, d.old, d.new);
        if let Some(dir) = Path::new(&new_path).parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        write_mode(&new_path, &render_plist(&n.exe, &n.config, &n.log, &n.path))
            .map_err(|e| format!("{new_path}: {e}"))?;
        out.push(format!("launchd: wrote {new_path}"));
    }
    if was_loaded && !loaded_as(c, LABEL) {
        let boot = (c.run)(&["bootstrap".to_owned(), domain(c), new_path.clone()]);
        if boot.status != Some(0) {
            return Err(format!(
                "launchctl bootstrap {new_path} failed: {}; {old_path} is kept so the earlier agent can be restored",
                boot.stderr.trim()
            ));
        }
        out.push(format!("launchd: loaded {LABEL}"));
    }
    let keep = plist_backup(d.new);
    if let Some(dir) = Path::new(&keep).parent() {
        std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
    }
    std::fs::copy(&old_path, &keep).map_err(|e| format!("{keep}: {e}"))?;
    std::fs::remove_file(&old_path).map_err(|e| format!("{old_path}: {e}"))?;
    out.push(format!("launchd: removed {old_path}, a copy is at {keep}"));
    Ok(out)
}

pub fn resume_launchd<O: Ops>(c: &SvcCtx<'_, O>) {
    let old = old_plist_path(&c.home);
    if Path::new(&old).exists() && !loaded_as(c, OLD_LABEL) {
        let _ = (c.run)(&["bootstrap".to_owned(), domain(c), old]);
    }
}

pub fn describe_systemd(home: &str) -> Vec<String> {
    let (old, new) = (old_unit_path(home), unit_path(home));
    if !Path::new(&old).exists() {
        return vec!["systemd: no earlier unit, nothing to do".to_owned()];
    }
    vec![
        format!("systemd: disable {OLD_UNIT}, write {UNIT} at {new}, enable it, remove {old}"),
        format!(
            "systemd: undo with: systemctl --user disable --now {UNIT}; rm {new}; restore {old}; systemctl --user enable --now {OLD_UNIT}"
        ),
    ]
}

fn ctl<O: Ops>(c: &Linux<'_, O>, args: &[&str]) -> crate::commands::service::Exec {
    let mut full = vec!["--user"];
    full.extend_from_slice(args);
    (c.run)("systemctl", &full)
}

pub fn quiesce_unit<O: Ops>(c: &Linux<'_, O>) -> Result<bool, String> {
    if !Path::new(&old_unit_path(&c.home)).exists() {
        return Ok(false);
    }
    let active = ctl(c, &["is-active", OLD_UNIT]).stdout.trim() == "active";
    if active {
        let done = ctl(c, &["disable", "--now", OLD_UNIT]);
        if done.status != Some(0) {
            return Err(format!(
                "systemctl --user disable --now {OLD_UNIT} failed: {}",
                done.stderr.trim()
            ));
        }
    }
    Ok(active)
}

pub fn finish_unit<O: Ops>(
    c: &Linux<'_, O>,
    d: &Dirs<'_>,
    was_active: bool,
) -> Result<Vec<String>, String> {
    let (old_path, new_path) = (old_unit_path(&c.home), unit_path(&c.home));
    let Ok(text) = std::fs::read_to_string(&old_path) else {
        return Ok(vec!["systemd: no earlier unit, nothing to do".to_owned()]);
    };
    let mut out = Vec::new();
    if !Path::new(&new_path).exists() {
        let old = parse_unit(&text)
            .ok_or_else(|| format!("{old_path} has no `serve --config` command to carry over"))?;
        let n = shifted(&old, d.exe, d.old, d.new);
        if let Some(dir) = Path::new(&new_path).parent() {
            std::fs::create_dir_all(dir).map_err(|e| format!("{}: {e}", dir.display()))?;
        }
        crate::private_file::write_private(
            &new_path,
            &render_unit(&n.exe, &n.config, &n.log, &n.path),
        )
        .map_err(|e| format!("{new_path}: {e}"))?;
        out.push(format!("systemd: wrote {new_path}"));
    }
    std::fs::remove_file(&old_path).map_err(|e| format!("{old_path}: {e}"))?;
    out.push(format!("systemd: removed {old_path}"));
    let mut steps = vec![vec!["daemon-reload"], vec!["enable", UNIT]];
    if was_active {
        steps.push(vec!["restart", UNIT]);
    }
    for s in steps {
        let done = ctl(c, &s);
        if done.status != Some(0) {
            return Err(format!(
                "systemctl --user {} failed: {}",
                s.join(" "),
                done.stderr.trim()
            ));
        }
    }
    out.push(format!("systemd: enabled {UNIT}"));
    Ok(out)
}

pub fn resume_unit<O: Ops>(c: &Linux<'_, O>) {
    if Path::new(&old_unit_path(&c.home)).exists() {
        let _ = ctl(c, &["enable", "--now", OLD_UNIT]);
    }
}
