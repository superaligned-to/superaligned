#![forbid(unsafe_code)]

use std::collections::{BTreeMap, BTreeSet};
use std::io::Write;
use std::path::{Path, PathBuf};
use std::process::ExitCode;
use std::sync::Arc;

use memory_bench::rerank_replay::{
    Class, Corpus, Drift, Tally, Verdicts, agreement, class_counts, classify, cross_arm,
    decide_arm, drift, jaccard, kept_of, packed_json, read_recalls, read_user_turns, recent_for,
    simulate, verdicts_json,
};
use memory_core::js_json::JsonValue;
use memory_service::config::parse_config;
use memory_service::decide::DecisionModel;
use memory_service::decide::rerank::{DEADLINE_MS, FLOOR, RECENT, TOP_K};
use memory_service::decide::select::{
    DecisionConfig, DecisionProvider, describe_decision, select_decision_model,
};
use memory_service::env_compat::process_env;
use memory_service::llm::select::select_transport;
use memory_service::llm::{LlmOptions, create_llm_client};

const USAGE: &str = "\
rerank-replay --export DIR --out FILE [--count N] [--deadline-ms N] [--floor N]
              [--top-k N] [--classes real,subagent] [--variants prompt,recent]
              [--salts a[,b]] [--decide 1 --work DIR] [--rerank-url URL]

Offline replay of the C1 relevance step (plan 003, pack simulation) over a
read-only export: recall-journal.jsonl, ingest-journal.jsonl (user turns only)
and memories/. Nothing under --export is written. Arms:
  baseline   the recorded ranked list re-packed by the simulator
  decide     one batched yes/no call per recall through the configured
             decision model (MEMORY_DECISION_* env; provider chat also
             reads the MEMORY_LLM_* env and keeps its cost files in --work)
  cross      a TEI-compatible /rerank endpoint (local cross-encoder)
Each arm keeps the top --floor candidates, judges the top --top-k, and falls
back to baseline on timeout or error. --out gets one JSON line per recall with
every probability, so thresholds can be fitted once labels exist. No labels
are produced here: precision, useful-lost and harmful-kept need the judge.";

fn arg(name: &str) -> Option<String> {
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == name {
            return args.next();
        }
    }
    None
}

fn num(name: &str, dflt: usize) -> Result<usize, String> {
    arg(name).map_or(Ok(dflt), |v| {
        v.parse()
            .map_err(|_| format!("{name} expects a number, got {v:?}"))
    })
}

fn list(name: &str, dflt: &str) -> Vec<String> {
    arg(name)
        .unwrap_or_else(|| dflt.to_owned())
        .split(',')
        .map(|s| s.trim().to_owned())
        .filter(|s| !s.is_empty())
        .collect()
}

fn inside(path: &Path, dir: &Path) -> bool {
    let canon = |p: &Path| p.canonicalize().unwrap_or_else(|_| p.to_path_buf());
    let parent = path.parent().map_or_else(|| PathBuf::from("."), canon);
    parent.starts_with(canon(dir))
}

fn decision_model(work: Option<&String>) -> Result<Option<Arc<dyn DecisionModel>>, String> {
    let env = process_env();
    let d = DecisionConfig::from_env(&env)?;
    if d.provider == DecisionProvider::None {
        return Err("--decide 1 needs MEMORY_DECISION_PROVIDER (jev, openai or chat)".to_owned());
    }
    let chat = if d.provider == DecisionProvider::Chat {
        let work = work.ok_or("provider chat needs --work DIR for the client's cost files")?;
        let raw = JsonValue::Object(vec![
            ("data_dir".to_owned(), JsonValue::String(work.clone())),
            (
                "storage_driver".to_owned(),
                JsonValue::String("filesystem".to_owned()),
            ),
        ]);
        let home = env.get("HOME").cloned().unwrap_or_default();
        let cfg = parse_config(&raw, &env, &home).map_err(|e| e.text().to_owned())?;
        let transport = select_transport(&cfg, None).map_err(|e| e.message)?;
        let (fast, deep) = (cfg.model_fast.clone(), cfg.model_deep.clone());
        let client = create_llm_client(LlmOptions {
            transport,
            max_in_flight: 1,
            max_queue: 8,
            models: Box::new(move || (fast.clone(), deep.clone())),
        });
        Some((Arc::new(client), cfg.model_fast.clone()))
    } else {
        None
    };
    eprintln!("decision model: {}", describe_decision(&d));
    select_decision_model(&d, chat, None).map_err(|e| e.to_string())
}

struct Arm {
    name: String,
    kind: Kind,
    salt: String,
}

enum Kind {
    Decide { recent: bool },
    Cross,
}

async fn run() -> Result<(), String> {
    let (Some(export), Some(out)) = (arg("--export"), arg("--out")) else {
        return Err(USAGE.to_owned());
    };
    let (export, out) = (PathBuf::from(export), PathBuf::from(out));
    if inside(&out, &export) {
        return Err(format!("--out must not be inside {}", export.display()));
    }
    if out.exists() {
        return Err(format!("{} exists; pass a fresh path", out.display()));
    }
    memory_service::tls::install_crypto_provider();
    let deadline = num("--deadline-ms", DEADLINE_MS as usize)? as u64;
    let floor = num("--floor", FLOOR)?;
    let k = num("--top-k", TOP_K)?;
    let classes: BTreeSet<Class> = list("--classes", "real,subagent")
        .iter()
        .map(|c| Class::parse(c).ok_or_else(|| format!("unknown class {c}")))
        .collect::<Result<_, _>>()?;
    let salts = list("--salts", "a");
    let work = arg("--work");
    if let Some(w) = &work
        && inside(&PathBuf::from(w).join("x"), &export)
    {
        return Err(format!("--work must not be inside {}", export.display()));
    }
    let model = if arg("--decide").is_some_and(|v| v == "1") {
        decision_model(work.as_ref())?
    } else {
        None
    };
    let cap = model.as_ref().map_or(k, |m| match m.caps().max_questions {
        0 => k,
        n => n.min(k),
    });
    let rerank_url = arg("--rerank-url");
    let mut arms: Vec<Arm> = Vec::new();
    if model.is_some() {
        for v in list("--variants", "prompt,recent") {
            for s in &salts {
                arms.push(Arm {
                    name: format!("decide:{v}:{s}"),
                    kind: Kind::Decide {
                        recent: v == "recent",
                    },
                    salt: s.clone(),
                });
            }
        }
    }
    if rerank_url.is_some() {
        arms.push(Arm {
            name: "cross".to_owned(),
            kind: Kind::Cross,
            salt: String::new(),
        });
    }

    let t = std::time::Instant::now();
    let mut recs = read_recalls(&export.join("recall-journal.jsonl"))?;
    let all_classes = classify(&recs);
    let mut classes_of = all_classes.clone();
    if let Some(n) = arg("--count") {
        let n: usize = n.parse().map_err(|_| "--count expects a number")?;
        recs.truncate(n);
        classes_of.truncate(n);
    }
    let turns = read_user_turns(&export.join("ingest-journal.jsonl"))?;
    let mut corpus = Corpus::open(&export.join("memories"))?;
    eprintln!(
        "loaded {} recalls, {} sessions with user turns in {:.1}s",
        recs.len(),
        turns.len(),
        t.elapsed().as_secs_f64()
    );

    let http = reqwest::Client::builder()
        .build()
        .map_err(|e| e.to_string())?;
    let mut sink = std::fs::File::create(&out).map_err(|e| format!("{}: {e}", out.display()))?;
    let mut tallies: BTreeMap<(String, Class), Tally> = BTreeMap::new();
    let mut agree: BTreeMap<String, (usize, usize, f64)> = BTreeMap::new();
    let mut total_drift = Drift::default();
    let mut fidelity: Vec<f64> = Vec::new();
    let mut with_recent = 0usize;

    for (i, (r, class)) in recs.iter().zip(&classes_of).enumerate() {
        let base = simulate(&mut corpus, r, None);
        fidelity.push(jaccard(&base.ids, &r.selected));
        let d = drift(&mut corpus, r, k);
        total_drift.missing += d.missing;
        total_drift.edited += d.edited;
        total_drift.checked += d.checked;
        let recent = recent_for(&turns, r, RECENT);
        if !recent.is_empty() {
            with_recent += 1;
        }
        let mut row = vec![
            ("i".to_owned(), JsonValue::Number(i as f64)),
            ("at".to_owned(), JsonValue::String(r.at.clone())),
            (
                "class".to_owned(),
                JsonValue::String(class.as_str().to_owned()),
            ),
            (
                "recorded".to_owned(),
                JsonValue::Object(vec![
                    (
                        "ids".to_owned(),
                        JsonValue::Array(
                            r.selected.iter().cloned().map(JsonValue::String).collect(),
                        ),
                    ),
                    ("tokens".to_owned(), JsonValue::Number(r.packed)),
                ]),
            ),
            ("baseline".to_owned(), packed_json(&base)),
            (
                "recentTurns".to_owned(),
                JsonValue::Number(recent.len() as f64),
            ),
        ];
        let judged = classes.contains(class) && r.ranked.len() > floor;
        let mut results: Vec<JsonValue> = Vec::new();
        let mut by_variant: BTreeMap<String, Verdicts> = BTreeMap::new();
        for arm in &arms {
            if !judged {
                continue;
            }
            let v = match (&arm.kind, &model) {
                (Kind::Decide { recent: with }, Some(m)) => {
                    let ctx: &[String] = if *with { &recent } else { &[] };
                    decide_arm(
                        m.as_ref(),
                        &mut corpus,
                        r,
                        ctx,
                        &format!("{}{}", arm.salt, r.prompt),
                        cap,
                        deadline,
                    )
                    .await
                }
                (Kind::Cross, _) => {
                    let url = rerank_url.as_deref().unwrap_or_default();
                    cross_arm(&http, url, &mut corpus, r, k, deadline).await
                }
                _ => continue,
            };
            let packed = match kept_of(&v, floor) {
                Some(keep) => simulate(&mut corpus, r, Some(&keep)),
                None => base.clone(),
            };
            tallies
                .entry((arm.name.clone(), *class))
                .or_default()
                .push(&v, floor, &packed, &base);
            let mut j = verdicts_json(&v, floor, &packed);
            if let JsonValue::Object(o) = &mut j {
                o.insert(0, ("arm".to_owned(), JsonValue::String(arm.name.clone())));
            }
            results.push(j);
            let variant = arm
                .name
                .rsplit_once(':')
                .map_or(arm.name.clone(), |(v, _)| v.to_owned());
            if let Some(prev) = by_variant.get(&variant) {
                if let Some((s, n, dl)) = agreement(prev, &v) {
                    let e = agree.entry(variant.clone()).or_insert((0, 0, 0.0));
                    e.0 += s;
                    e.1 += n;
                    e.2 += dl;
                }
            } else {
                by_variant.insert(variant, v);
            }
        }
        row.push(("arms".to_owned(), JsonValue::Array(results)));
        writeln!(sink, "{}", JsonValue::Object(row).to_json_string()).map_err(|e| e.to_string())?;
        if (i + 1) % 50 == 0 {
            eprintln!("{} / {}", i + 1, recs.len());
        }
    }

    let mut report = String::new();
    report.push_str(&format!(
        "recalls replayed: {} (of {} with a prompt in the journal)\n",
        recs.len(),
        all_classes.len()
    ));
    for (c, n) in class_counts(&classes_of) {
        report.push_str(&format!("  class {:<12} {n}\n", c.as_str()));
    }
    let mean = |xs: &[f64]| xs.iter().sum::<f64>() / xs.len().max(1) as f64;
    report.push_str(&format!(
        "recalls with earlier user turns: {with_recent}\ntop-{k} drift: {} candidates checked, {} missing, {} edited after the recall\nsimulator fidelity (jaccard of simulated vs recorded packed ids): mean {:.2}\n",
        total_drift.checked,
        total_drift.missing,
        total_drift.edited,
        mean(&fidelity)
    ));
    if arms.is_empty() {
        report.push_str(
            "no model arm configured: pass --decide 1 (with MEMORY_DECISION_*) or --rerank-url\n",
        );
    }
    for ((name, class), t) in &tallies {
        report.push_str(&t.render(&format!("{name} [{}]", class.as_str())));
    }
    for (v, (s, n, dl)) in &agree {
        report.push_str(&format!(
            "{v}: verdict agreement across salts {s}/{n} ({:.1}%), mean |dp| {:.3}\n",
            100.0 * *s as f64 / (*n).max(1) as f64,
            dl / (*n).max(1) as f64
        ));
    }
    report.push_str("not measured: precision, useful-lost, harmful-kept, skip precision (no labels; needs the plan-003 judge)\n");
    print!("{report}");
    Ok(())
}

fn main() -> ExitCode {
    let rt = match tokio::runtime::Builder::new_multi_thread()
        .enable_all()
        .build()
    {
        Ok(rt) => rt,
        Err(e) => {
            eprintln!("{e}");
            return ExitCode::FAILURE;
        }
    };
    match rt.block_on(run()) {
        Ok(()) => ExitCode::SUCCESS,
        Err(e) => {
            eprintln!("{e}");
            ExitCode::FAILURE
        }
    }
}
