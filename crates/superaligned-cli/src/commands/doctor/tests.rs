use std::collections::BTreeMap;

use bfm_engine::core::compat::{Env, env_of};

use super::*;
use crate::harness::plan::{InstallOpts, plan_for_env};

const HOME: &str = "/home/op";

fn probe(files: BTreeMap<String, String>, env: Env) -> HarnessProbe {
    HarnessProbe {
        home: HOME.to_owned(),
        env,
        read_text: Box::new(move |p| files.get(p).cloned()),
    }
}

fn installed(harness: &str, env: &Env) -> BTreeMap<String, String> {
    let plan = plan_for_env(
        &InstallOpts {
            harness: harness.to_owned(),
            url: "http://127.0.0.1:8081".to_owned(),
            token: None,
            home: HOME.to_owned(),
        },
        env,
    )
    .unwrap_or_else(|e| panic!("{e}"));
    plan.targets
        .into_iter()
        .map(|t| (t.path, t.contents))
        .collect()
}

#[test]
fn a_default_run_checks_mcp_registration() {
    let env = Env::new();
    let r = run_harness_doctor_with(&probe(installed("claude-code", &env), env));
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    let text = r.out.join("\n");
    assert!(
        text.contains("mcp server (claude-code): superaligned in /home/op/.claude.json"),
        "{text}"
    );
}

#[test]
fn every_harness_registration_is_found() {
    let env = env_of([
        ("CODEX_HOME", "/home/op/custom-codex"),
        ("XDG_CONFIG_HOME", "/home/op/custom-xdg"),
    ]);
    assert_eq!(crate::harness::plan::HARNESS_IDS.len(), 20);
    for h in crate::harness::plan::HARNESS_IDS {
        let r = run_harness_doctor_with(&probe(installed(h, &env), env.clone()));
        assert_eq!(r.exit_code, 0, "{h}: {:?}", r.err);
        assert!(
            r.out
                .iter()
                .any(|l| l.starts_with(&format!("mcp server ({h}): superaligned in "))),
            "{h}: {:?}",
            r.out
        );
    }
}

#[test]
fn legacy_bfm_and_memory_registrations_are_recognized() {
    let mut files = BTreeMap::new();
    files.insert(
        "/home/op/.claude.json".to_owned(),
        r#"{"mcpServers":{"bfm":{"type":"stdio","command":"/opt/bin/bfm","args":["mcp-bridge"]}}}"#
            .to_owned(),
    );
    files.insert(
        "/home/op/.cursor/mcp.json".to_owned(),
        r#"{"mcpServers":{"memory":{"type":"stdio","command":"/opt/bin/memory","args":["mcp-bridge"]}}}"#
            .to_owned(),
    );
    let r = run_harness_doctor_with(&probe(files, Env::new()));
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    let text = r.out.join("\n");
    assert!(
        text.contains("mcp server (claude-code): bfm in /home/op/.claude.json"),
        "{text}"
    );
    assert!(
        text.contains("mcp server (cursor): memory in /home/op/.cursor/mcp.json"),
        "{text}"
    );
}

#[test]
fn no_mcp_registration_names_the_fix() {
    let r = run_harness_doctor_with(&probe(BTreeMap::new(), Env::new()));
    assert_eq!(r.exit_code, 1);
    assert_eq!(
        r.err,
        [
            "mcp server: superaligned is not registered with any harness. Run: superaligned connect claude-code"
        ]
    );
}

#[test]
fn doctor_handles_help_and_rejects_unknown_flags() {
    assert!(check_args(&[]).is_none());
    assert!(check_args(&crate::args::strs(&["--fix"])).is_none());

    let help = check_args(&crate::args::strs(&["--help"])).unwrap_or_else(|| panic!("help"));
    assert_eq!(help.exit_code, 0);
    assert!(help.out[0].contains("usage: superaligned doctor"));

    let short = check_args(&crate::args::strs(&["-h"])).unwrap_or_else(|| panic!("-h"));
    assert_eq!(short.exit_code, 0);

    let bad = check_args(&crate::args::strs(&["--bogus"])).unwrap_or_else(|| panic!("bad flag"));
    assert_eq!(bad.exit_code, 1);
    assert!(bad.err[0].contains("unknown flag: --bogus"));

    let pos = check_args(&crate::args::strs(&["extra"])).unwrap_or_else(|| panic!("extra arg"));
    assert_eq!(pos.exit_code, 1);
    assert!(pos.err[0].contains("unexpected argument: extra"));
}
