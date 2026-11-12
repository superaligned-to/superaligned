use memory_core::compat::Env;

use crate::harness::aclp::IDS;
use crate::harness::plan::path_join;

pub struct Install<'a> {
    pub aclp: &'a crate::harness::aclp_cli::Aclp,
    pub home: &'a str,
    pub env: &'a Env,
    pub read: &'a dyn Fn(&str) -> Option<String>,
    pub executable: &'a dyn Fn(&str) -> bool,
}

const OPENCLAW_FILES: [&str; 3] = ["index.mjs", "package.json", "openclaw.plugin.json"];

fn openclaw_dir(home: &str) -> String {
    path_join(&[home, ".openclaw", "extensions", "memory"])
}

pub fn installed(i: &Install) -> Vec<&'static str> {
    let mut out = Vec::new();
    if (i.read)(&path_join(&[&openclaw_dir(i.home), "openclaw.plugin.json"])).is_some() {
        out.push("openclaw");
    }
    for harness in IDS {
        let hooked = i
            .aclp
            .hooks
            .as_ref()
            .is_ok_and(|hs| hs.iter().any(|h| h.harness == harness && h.installed));
        if hooked {
            out.push(harness);
        }
    }
    out
}

fn check_bundles(i: &Install, hs: &[&str], out: &mut Vec<String>, err: &mut Vec<String>) {
    for h in hs {
        let (dir, files): (String, Vec<&str>) = match *h {
            "openclaw" => (openclaw_dir(i.home), OPENCLAW_FILES.to_vec()),
            _ => continue,
        };
        let missing: Vec<&str> = files
            .into_iter()
            .filter(|f| (i.read)(&path_join(&[&dir, f])).is_none())
            .collect();
        if missing.is_empty() {
            out.push(format!("{h} plugin: {dir}"));
        } else {
            err.push(format!(
                "{h} plugin: {dir} is missing {}. Run: bfm install {h}",
                missing.join(", ")
            ));
        }
    }
}

pub fn check_install(i: &Install, out: &mut Vec<String>, err: &mut Vec<String>) -> Option<bool> {
    let hs = installed(i);
    if hs.is_empty() {
        if let Err(e) = &i.aclp.hooks {
            out.push(format!("warning: aclp: {e}"));
        }
        err.push(
            "harness hooks: no ACLP hook is installed for any harness. Run: bfm install claude-code"
                .to_owned(),
        );
        return None;
    }
    let before = err.len();
    let ids: Vec<&&str> = hs.iter().filter(|h| IDS.contains(h)).collect();
    if !ids.is_empty() {
        check_aclp(i, &ids, out, err);
    }
    check_bundles(i, &hs, out, err);
    Some(err.len() > before)
}

fn check_aclp(i: &Install, hs: &[&&str], out: &mut Vec<String>, err: &mut Vec<String>) {
    use crate::harness::aclp_cli::{EVENTS, SERVER, ours};
    let rows = match &i.aclp.servers {
        Ok(r) => r,
        Err(e) => {
            out.push(format!("warning: aclp: {e}; ACLP server checks skipped"));
            return;
        }
    };
    let row = ours(rows);
    for h in hs {
        out.push(format!("aclp hook ({h}): installed"));
        match row {
            None => err.push(format!(
                "aclp server: {SERVER} is not registered, so {h} events do not reach BFM. Run: bfm install {h}"
            )),
            Some(r) if !r.harnesses.covers(h) => err.push(format!(
                "aclp server: {} is not registered for {h}. Run: bfm install {h}",
                r.name
            )),
            Some(r) => {
                out.push(format!("aclp server ({h}): {} at {}", r.name, r.endpoint));
                let off: Vec<&str> = EVENTS
                    .iter()
                    .copied()
                    .filter(|e| !r.events.iter().any(|x| x == e))
                    .collect();
                if !off.is_empty() {
                    out.push(format!(
                        "warning: aclp server: {} is not shared {}; turn them on with `aclp server events {}`",
                        r.name,
                        off.join(", "),
                        r.name
                    ));
                }
            }
        }
    }
}

pub fn is_executable(p: &str) -> bool {
    use std::os::unix::fs::PermissionsExt;
    std::fs::metadata(p).is_ok_and(|m| m.is_file() && m.permissions().mode() & 0o111 != 0)
}
