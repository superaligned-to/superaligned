//! `memory-bench` — the measurement driver (unpublished).
//!
//! Deterministic seeded workload generation, the replay/diff runner that
//! normalizes per the written rules, and the comparison-report generator.
//! Never targets a live store: the runner is given a base URL, and the caller
//! owns the single-writer rule (snapshot discipline: the lane's
//! fixture server boots on a throwaway temp store).
//!
//! ```text
//! memory-bench workload --out DIR [--seed N] [--memories N] [--namespaces N]
//!                                [--queries N] [--manifest FILE] [--journey-out FILE]
//!                                [--max-entries N]
//! memory-bench replay --journal FILE --target URL [--secret NAME=VALUE]...
//!                           [--timeout-ms N]
//! memory-bench diff   --journal FILE --left URL --right URL [--secret NAME=VALUE]...
//!                           [--timeout-ms N]
//! memory-bench report --results FILE [--out FILE]
//! ```
//!
//! `--secret NAME=VALUE` may repeat and applies to every target of the run (the
//! same synthetic credential is what a shadow comparison presents to both
//! engines). Exit codes: 0 matched, 1 divergences or failures, 2 usage or I/O
//! error.

#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::PathBuf;
use std::process::ExitCode;
use std::time::Duration;

use memory_bench::journal::Journal;
use memory_bench::replay::{Runner, Target, render_outcomes};
use memory_bench::workload::{self, Spec};
use memory_core::js_json::JsonValue;

const USAGE: &str = "\
memory-bench — the measurement driver

  workload --out DIR [--seed N] [--memories N] [--namespaces N] [--queries N]
           [--manifest FILE] [--journey-out FILE] [--max-entries N]
      Generate the seeded corpus into a store tree; optionally record the
      manifest and the synthetic journey journal.

  replay --journal FILE --target URL [--secret NAME=VALUE]... [--timeout-ms N]
      Replay a recorded fixture against one engine and report divergences.

  diff --journal FILE --left URL --right URL [--secret NAME=VALUE]...
       [--timeout-ms N]
      Send a journey to two engines and report where their answers diverge.

  recall --target URL --queries FILE [--warmup N] [--count N] [--fresh-conn 1]
      Time POST /v1/recalls over the queries file (cycled) and print percentiles.

  report --results FILE [--out FILE]
      Render the comparison report (every protocol scenario, measured or
      unmeasured) from a results document.

Exit codes: 0 matched, 1 divergences or failures, 2 usage or I/O error.";

/// The parsed command line: `--name value` pairs in order (a flag may repeat;
/// `get` reads the first, `all` every one) plus any bare positionals.
#[derive(Default)]
struct Flags {
    pairs: Vec<(String, String)>,
    positionals: Vec<String>,
}

impl Flags {
    fn parse(args: &[String]) -> Result<Self, String> {
        let mut flags = Flags::default();
        let mut index = 0;
        while index < args.len() {
            let arg = &args[index];
            if let Some(name) = arg.strip_prefix("--") {
                let value = args
                    .get(index + 1)
                    .filter(|value| !value.starts_with("--"))
                    .ok_or_else(|| format!("--{name} needs a value"))?;
                flags.pairs.push((name.to_owned(), value.clone()));
                index += 2;
            } else {
                flags.positionals.push(arg.clone());
                index += 1;
            }
        }
        Ok(flags)
    }

    fn get(&self, name: &str) -> Option<&str> {
        self.pairs
            .iter()
            .find(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
    }

    fn all(&self, name: &str) -> Vec<&str> {
        self.pairs
            .iter()
            .filter(|(key, _)| key == name)
            .map(|(_, value)| value.as_str())
            .collect()
    }

    fn number(&self, name: &str) -> Result<Option<f64>, String> {
        match self.get(name) {
            None => Ok(None),
            Some(value) => value
                .parse::<f64>()
                .map(Some)
                .map_err(|_| format!("--{name} expects a number, got {value:?}")),
        }
    }

    fn require(&self, name: &str, command: &str) -> Result<String, String> {
        self.get(name)
            .map(str::to_owned)
            .ok_or_else(|| format!("{command} needs --{name}"))
    }

    fn secrets(&self) -> Result<BTreeMap<String, String>, String> {
        let mut secrets = BTreeMap::new();
        for value in self.all("secret") {
            let (name, secret) = value
                .split_once('=')
                .ok_or_else(|| format!("--secret expects NAME=VALUE, got {value:?}"))?;
            secrets.insert(name.to_owned(), secret.to_owned());
        }
        Ok(secrets)
    }

    fn no_positionals(&self) -> Result<(), String> {
        if self.positionals.is_empty() {
            Ok(())
        } else {
            Err(format!("unexpected arguments: {:?}", self.positionals))
        }
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    let args: Vec<String> = std::env::args().skip(1).collect();
    if args.is_empty() {
        eprintln!("{USAGE}");
        return ExitCode::from(2);
    }
    if args[0] == "--help" || args[0] == "-h" {
        println!("{USAGE}");
        return ExitCode::SUCCESS;
    }
    let command = args[0].clone();
    let result = match command.as_str() {
        "workload" => workload_command(&args[1..]).await,
        "replay" => replay_command(&args[1..]).await,
        "diff" => diff_command(&args[1..]).await,
        "report" => report_command(&args[1..]),
        "recall" => recall_command(&args[1..]).await,
        other => Err(format!("unknown command {other:?}\n\n{USAGE}")),
    };
    match result {
        Ok(code) => code,
        Err(message) => {
            eprintln!("memory-bench  {message}");
            ExitCode::from(2)
        }
    }
}

async fn workload_command(args: &[String]) -> Result<ExitCode, String> {
    let flags = Flags::parse(args)?;
    flags.no_positionals()?;
    let out = PathBuf::from(flags.require("out", "workload")?);
    let mut spec = Spec::corpus_w();
    if let Some(seed) = flags.number("seed")? {
        spec.seed = seed as u64;
    }
    if let Some(memories) = flags.number("memories")? {
        spec.memories = memories as usize;
    }
    if let Some(namespaces) = flags.number("namespaces")? {
        spec.namespaces = namespaces as usize;
    }
    if let Some(queries) = flags.number("queries")? {
        spec.queries = queries as usize;
    }
    if spec.memories == 0 || spec.namespaces == 0 {
        return Err("--memories and --namespaces must be positive".to_owned());
    }

    let corpus = workload::corpus(&spec);
    let queries = workload::queries(&spec, &corpus);
    std::fs::create_dir_all(&out).map_err(|error| format!("{}: {error}", out.display()))?;
    workload::write_corpus_with(&out, &corpus, flags.get("graph").is_some())
        .await
        .map_err(|error| format!("writing the corpus: {error}"))?;

    if let Some(path) = flags.get("queries-out") {
        let lines: String = queries
            .iter()
            .map(|q| {
                let o = JsonValue::Object(vec![
                    ("prompt".to_owned(), JsonValue::from(q.prompt.as_str())),
                    (
                        "namespace".to_owned(),
                        JsonValue::from(q.namespace.as_str()),
                    ),
                ]);
                format!("{}\n", o.to_json_string())
            })
            .collect();
        std::fs::write(path, lines).map_err(|error| format!("{path}: {error}"))?;
    }

    let manifest = workload::manifest(&spec, &corpus, &queries);
    let manifest_path = flags
        .get("manifest")
        .map(PathBuf::from)
        .unwrap_or_else(|| out.join("manifest.json"));
    std::fs::write(&manifest_path, format!("{}\n", manifest.to_json_string()))
        .map_err(|error| format!("{}: {error}", manifest_path.display()))?;

    if let Some(journey_path) = flags.get("journey-out") {
        let max_entries = match flags.number("max-entries")? {
            Some(value) if value > 0.0 => value as usize,
            _ => usize::MAX,
        };
        let journal = workload::journeys(&spec, &corpus, &queries, max_entries);
        let body = workload::journal_json(&journal).to_json_string();
        let journey_path = PathBuf::from(journey_path);
        if let Some(parent) = journey_path.parent() {
            std::fs::create_dir_all(parent)
                .map_err(|error| format!("{}: {error}", parent.display()))?;
        }
        std::fs::write(&journey_path, format!("{body}\n"))
            .map_err(|error| format!("{}: {error}", journey_path.display()))?;
        println!(
            "workload  journeys ok - {} requests -> {}",
            journal.entries.len(),
            journey_path.display()
        );
    }
    println!(
        "workload  ok - {} memories, {} namespaces, {} queries, digest {} -> {}",
        corpus.len(),
        spec.namespaces,
        queries.len(),
        &workload::digest(&corpus)[..16],
        out.display()
    );
    Ok(ExitCode::SUCCESS)
}

fn target(
    flags: &Flags,
    url_name: &str,
    secrets: &BTreeMap<String, String>,
) -> Result<Target, String> {
    let url = flags.require(url_name, "this command")?;
    let mut target = Target::new(url_name, &url);
    for (name, value) in secrets {
        target = target.with_secret(name, value);
    }
    Ok(target)
}

fn timeout_of(flags: &Flags) -> Result<Duration, String> {
    match flags.number("timeout-ms")? {
        Some(value) if value > 0.0 => Ok(Duration::from_millis(value as u64)),
        Some(_) => Err("--timeout-ms must be positive".to_owned()),
        None => Ok(Duration::from_secs(10)),
    }
}

async fn replay_command(args: &[String]) -> Result<ExitCode, String> {
    let flags = Flags::parse(args)?;
    flags.no_positionals()?;
    let journal_path = PathBuf::from(flags.require("journal", "replay")?);
    let journal = Journal::from_file(&journal_path).map_err(|error| error.to_string())?;
    let secrets = flags.secrets()?;
    let target = target(&flags, "target", &secrets)?;
    let runner = Runner::new(timeout_of(&flags)?).map_err(|error| error.to_string())?;
    let outcomes = runner
        .replay_golden(&journal, &target)
        .await
        .map_err(|error| error.to_string())?;
    print!(
        "{}",
        render_outcomes(
            &journal_path.display().to_string(),
            journal.oracle.commit.as_deref().unwrap_or("unrecorded"),
            &target.base_url,
            &outcomes,
        )
    );
    Ok(finish(&outcomes))
}

async fn diff_command(args: &[String]) -> Result<ExitCode, String> {
    let flags = Flags::parse(args)?;
    flags.no_positionals()?;
    let journal_path = PathBuf::from(flags.require("journal", "diff")?);
    let journal = Journal::from_file(&journal_path).map_err(|error| error.to_string())?;
    if journal.entries.iter().any(|entry| entry.response.is_some()) {
        return Err(
            "diff replays a journey (no recorded responses); use `replay` for a fixture".to_owned(),
        );
    }
    let secrets = flags.secrets()?;
    let left = target(&flags, "left", &secrets)?;
    let right = target(&flags, "right", &secrets)?;
    let runner = Runner::new(timeout_of(&flags)?).map_err(|error| error.to_string())?;
    let outcomes = runner
        .differential(&journal, &left, &right)
        .await
        .map_err(|error| error.to_string())?;
    print!(
        "{}",
        render_outcomes(
            &journal_path.display().to_string(),
            &format!("{} (journey)", left.base_url),
            &right.base_url,
            &outcomes,
        )
    );
    Ok(finish(&outcomes))
}

fn finish(outcomes: &[memory_bench::replay::EntryOutcome]) -> ExitCode {
    if all_ok(outcomes) {
        ExitCode::SUCCESS
    } else {
        ExitCode::from(1)
    }
}

fn all_ok(outcomes: &[memory_bench::replay::EntryOutcome]) -> bool {
    outcomes
        .iter()
        .all(memory_bench::replay::EntryOutcome::is_ok)
}

fn report_command(args: &[String]) -> Result<ExitCode, String> {
    let flags = Flags::parse(args)?;
    flags.no_positionals()?;
    let results_path = PathBuf::from(flags.require("results", "report")?);
    let text = std::fs::read_to_string(&results_path)
        .map_err(|error| format!("{}: {error}", results_path.display()))?;
    let results = memory_bench::json_value(&text)
        .map_err(|error| format!("{}: {error}", results_path.display()))?;
    let markdown = memory_bench::report::render(&results).map_err(|error| error.to_string())?;
    match flags.get("out") {
        Some(out) => {
            let out = PathBuf::from(out);
            if let Some(parent) = out.parent() {
                std::fs::create_dir_all(parent)
                    .map_err(|error| format!("{}: {error}", parent.display()))?;
            }
            std::fs::write(&out, markdown)
                .map_err(|error| format!("{}: {error}", out.display()))?;
            println!("report  ok -> {}", out.display());
        }
        None => print!("{markdown}"),
    }
    Ok(ExitCode::SUCCESS)
}

async fn recall_command(args: &[String]) -> Result<ExitCode, String> {
    let flags = Flags::parse(args)?;
    let target = flags.require("target", "recall")?;
    let qfile = flags.require("queries", "recall")?;
    let warmup = flags.number("warmup")?.unwrap_or(100.0) as usize;
    let count = flags.number("count")?.unwrap_or(500.0) as usize;
    let fresh = flags.get("fresh-conn").is_some();
    let text = std::fs::read_to_string(&qfile).map_err(|err| format!("{qfile}: {err}"))?;
    let bodies: Vec<String> = text
        .lines()
        .filter(|l| !l.is_empty())
        .map(str::to_owned)
        .collect();
    if bodies.is_empty() {
        return Err("empty queries file".to_owned());
    }
    let _ = rustls::crypto::ring::default_provider().install_default();
    let mut b = reqwest::Client::builder().no_proxy();
    if fresh {
        b = b.pool_max_idle_per_host(0);
    }
    let client = b.build().map_err(|err| err.to_string())?;
    let url = format!("{}/v1/recalls", target.trim_end_matches('/'));
    let mut lat: Vec<f64> = Vec::with_capacity(count);
    let mut bytes = 0usize;
    for i in 0..warmup + count {
        let body = bodies[i % bodies.len()].clone();
        let t = std::time::Instant::now();
        let res = client
            .post(&url)
            .header("content-type", "application/json")
            .body(body)
            .send()
            .await
            .map_err(|err| err.to_string())?;
        let status = res.status();
        let buf = res.bytes().await.map_err(|err| err.to_string())?;
        let ms = t.elapsed().as_secs_f64() * 1000.0;
        if !status.is_success() {
            return Err(format!("request {i}: status {status}"));
        }
        if i >= warmup {
            lat.push(ms);
            bytes += buf.len();
        }
    }
    lat.sort_by(f64::total_cmp);
    let pct = |p: f64| lat[(((lat.len() as f64) * p).ceil() as usize).clamp(1, lat.len()) - 1];
    println!(
        "{{\"n\":{},\"p50\":{:.3},\"p95\":{:.3},\"p99\":{:.3},\"max\":{:.3},\"mean_bytes\":{}}}",
        lat.len(),
        pct(0.50),
        pct(0.95),
        pct(0.99),
        lat[lat.len() - 1],
        bytes / lat.len()
    );
    Ok(ExitCode::SUCCESS)
}

#[cfg(test)]
mod tests {
    use super::*;
    use memory_bench::diff::{Diff, Reason};
    use memory_bench::replay::EntryOutcome;

    fn args(list: &[&str]) -> Vec<String> {
        list.iter().map(|value| (*value).to_owned()).collect()
    }

    #[test]
    fn flags_carry_repeats_and_positionals() {
        let flags = Flags::parse(&args(&[
            "--journal",
            "f.json",
            "--secret",
            "a=1",
            "--secret",
            "b=2",
            "extra",
        ]))
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(flags.get("journal"), Some("f.json"));
        assert_eq!(flags.all("secret"), ["a=1", "b=2"]);
        assert_eq!(flags.positionals, ["extra"]);
        assert!(flags.no_positionals().is_err());
    }

    #[test]
    fn a_flag_without_a_value_is_refused() {
        let error = Flags::parse(&args(&["replay", "--journal"])).err();
        assert!(error.is_some());
    }

    #[test]
    fn secrets_parse_name_value_pairs_and_keep_equals_signs() {
        let flags = Flags::parse(&args(&["--secret", "cookie=a=b"]))
            .unwrap_or_else(|error| panic!("{error}"));
        let secrets = flags.secrets().unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(secrets.get("cookie").map(String::as_str), Some("a=b"));

        let bad =
            Flags::parse(&args(&["--secret", "cookie"])).unwrap_or_else(|error| panic!("{error}"));
        assert!(
            bad.secrets().is_err(),
            "a secret without = is a usage error"
        );
    }

    #[test]
    fn numbers_and_timeouts_are_validated() {
        let flags =
            Flags::parse(&args(&["--timeout-ms", "250"])).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(
            timeout_of(&flags).unwrap_or_else(|error| panic!("{error}")),
            Duration::from_millis(250)
        );
        let zero =
            Flags::parse(&args(&["--timeout-ms", "0"])).unwrap_or_else(|error| panic!("{error}"));
        assert!(timeout_of(&zero).is_err());
        let not_a_number =
            Flags::parse(&args(&["--seed", "soon"])).unwrap_or_else(|error| panic!("{error}"));
        assert!(not_a_number.number("seed").is_err());
        let missing = Flags::parse(&args(&[])).unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(missing.number("seed").unwrap_or(None), None);
    }

    #[test]
    fn the_run_verdict_is_ok_only_for_clean_runs() {
        assert!(all_ok(&[]));
        let clean = EntryOutcome {
            name: "GET /x".to_owned(),
            diffs: Vec::new(),
            error: None,
        };
        assert!(all_ok(std::slice::from_ref(&clean)));
        let diverged = EntryOutcome {
            name: "GET /x".to_owned(),
            diffs: vec![Diff {
                path: "body.total".to_owned(),
                reason: Reason::BodyValueMismatch,
                expected: "3".to_owned(),
                actual: "4".to_owned(),
            }],
            error: None,
        };
        assert!(!all_ok(&[clean, diverged]));
    }

    #[test]
    fn the_report_command_writes_the_rendered_markdown() {
        let dir = std::env::temp_dir().join(format!("memory-bench-report-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap_or_else(|error| panic!("{error}"));
        let results = dir.join("results.json");
        std::fs::write(
            &results,
            r#"{"title":"t","scenarios":[{"id":"S1","engine":"node","unit":"ms","median":10}]}"#,
        )
        .unwrap_or_else(|error| panic!("{error}"));
        let out = dir.join("report.md");
        let code = report_command(&args(&[
            "--results",
            &results.to_string_lossy(),
            "--out",
            &out.to_string_lossy(),
        ]))
        .unwrap_or_else(|error| panic!("{error}"));
        assert_eq!(format!("{code:?}"), format!("{:?}", ExitCode::SUCCESS));
        let markdown = std::fs::read_to_string(&out).unwrap_or_else(|error| panic!("{error}"));
        assert!(markdown.contains("### S1 "), "{markdown}");
        assert!(markdown.contains("unmeasured - no measurement recorded."));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
