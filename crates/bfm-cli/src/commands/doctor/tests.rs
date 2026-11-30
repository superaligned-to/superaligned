use std::collections::BTreeMap;

use bfm_engine::core::compat::Env;
use bfm_engine::service::config::{Config, parse_config};
use serde_json::Value;

use super::*;
use crate::harness::plan::{InstallOpts, plan_for};

fn cfg(extra: &str) -> Config {
    let raw = format!("data_dir = \"/tmp/nm-doctor-none\"\n{extra}");
    let v = bfm_engine::core::toml_json::parse(&raw).unwrap_or(Value::Null);
    match parse_config(&v, &Env::new(), "/home/x") {
        Ok(c) => c,
        Err(e) => panic!("{}", e.text()),
    }
}

const HOME: &str = "/home/op";

fn probe(files: BTreeMap<String, String>) -> HarnessProbe {
    HarnessProbe {
        home: HOME.to_owned(),
        read_text: Box::new(move |p| files.get(p).cloned()),
    }
}

fn installed(harness: &str) -> BTreeMap<String, String> {
    let plan = plan_for(&InstallOpts {
        harness: harness.to_owned(),
        bin: "/opt/bfm/bin/bfm".to_owned(),
        url: "http://127.0.0.1:8081".to_owned(),
        home: HOME.to_owned(),
        ..InstallOpts::default()
    })
    .unwrap_or_else(|e| panic!("{e}"));
    plan.targets
        .into_iter()
        .map(|t| (t.path, t.contents))
        .collect()
}

#[test]
fn a_default_run_makes_no_calls_and_marks_each_route_not_verified() {
    let r = run_doctor_with(&cfg(""), &probe(installed("claude-code")));
    assert_eq!(r.exit_code, 0, "{:?}", r.err);
    let text = r.out.join("\n");
    assert!(
        text.contains("embeddings: disabled — recall falls back to lexical search alone"),
        "{text}"
    );
    assert!(
        text.contains("mcp server (claude-code): bfm in /home/op/.claude.json"),
        "{text}"
    );
}

#[test]
fn configured_embeddings_are_described_and_left_unverified() {
    let c = cfg(
        "embedding_driver = \"openai-compatible\"\nembedding_model = \"e1\"\nembedding_base_url = \"http://127.0.0.1:11434/v1\"\n",
    );
    let r = run_doctor_with(&c, &probe(installed("cursor")));
    let text = r.out.join("\n");
    assert!(
        text.contains("embeddings e1: configured, not verified (run bfm doctor --verify)"),
        "{text}"
    );
}

#[test]
fn every_harness_registration_is_found() {
    for h in crate::harness::plan::HARNESS_IDS {
        let r = run_harness_doctor_with(&probe(installed(h)));
        assert_eq!(r.exit_code, 0, "{h}: {:?}", r.err);
        assert!(
            r.out
                .iter()
                .any(|l| l.starts_with(&format!("mcp server ({h}): bfm in "))),
            "{h}: {:?}",
            r.out
        );
    }
}

#[test]
fn no_mcp_registration_names_the_fix() {
    let r = run_harness_doctor_with(&probe(BTreeMap::new()));
    assert_eq!(r.exit_code, 1);
    assert_eq!(
        r.err,
        ["mcp server: bfm is not registered with any harness. Run: bfm install claude-code"]
    );
}
