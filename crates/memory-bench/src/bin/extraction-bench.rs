#![forbid(unsafe_code)]

use std::collections::BTreeMap;
use std::path::Path;
use std::process::ExitCode;

use memory_bench::extraction_bench::arm::{
    ARMS, Arm, Backend, DEFAULT_ARM, Kind, Scope, Status, pick,
};
use memory_bench::extraction_bench::fixture::{Conversation, built_in, parse};
use memory_bench::extraction_bench::report::{
    render_not_built, render_rule, render_skipped, render_table, render_verdict,
};
use memory_bench::extraction_bench::rule::{Comparison, RunStats, beats_default};
use memory_bench::extraction_bench::run::{ArmRun, Model, Skip, run_arm};
use memory_service::config::{LlmProvider, default_home, load_config_file};
use memory_service::env_compat::process_env;
use memory_service::llm::select::select_transport;

const USAGE: &str = "\
extraction-bench (--config FILE | --model LABEL=FILE ...) [--arms a,b] [--runs N]
                 [--fixture FILE] [--list]

Scores extraction on a corpus of coding conversations with hand-written gold
facts. Each --model is a memory config file (the same file the service reads);
repeat it for several model configurations. Each arm runs --runs times (default
3) per model and prints one table per arm and model. Arms that are not built
yet print 'not built yet'; arms the model's backend cannot run are skipped. Arms other than the baseline are compared with it
under the written rule. --list prints the arms, the corpus size and the rule.
No model is called by --list.";

fn arg(name: &str) -> Option<String> {
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == name {
            return args.next();
        }
    }

    None
}

fn args_of(name: &str) -> Vec<String> {
    let mut found = Vec::new();
    let mut args = std::env::args().skip(1);
    while let Some(a) = args.next() {
        if a == name
            && let Some(v) = args.next()
        {
            found.push(v);
        }
    }

    found
}

fn flag(name: &str) -> bool {
    std::env::args().skip(1).any(|a| a == name)
}

fn list(name: &str) -> Vec<String> {
    arg(name)
        .map(|v| {
            v.split(',')
                .map(|s| s.trim().to_owned())
                .filter(|s| !s.is_empty())
                .collect()
        })
        .unwrap_or_default()
}

fn runs() -> Result<usize, String> {
    arg("--runs").map_or(Ok(3), |v| {
        v.parse::<usize>()
            .ok()
            .filter(|n| *n > 0)
            .ok_or_else(|| format!("--runs expects a positive number, got {v:?}"))
    })
}

fn corpus() -> Result<Vec<Conversation>, String> {
    let Some(path) = arg("--fixture") else {
        return built_in();
    };

    let text = std::fs::read_to_string(&path).map_err(|e| format!("{path}: {e}"))?;

    parse(&text).map_err(|e| format!("{path}: {e}"))
}

fn model_specs() -> Result<Vec<(String, String)>, String> {
    let mut specs: Vec<(String, String)> = Vec::new();

    for spec in args_of("--model") {
        let (label, path) = spec
            .split_once('=')
            .ok_or_else(|| format!("--model expects LABEL=FILE, got {spec:?}"))?;
        specs.push((label.to_owned(), path.to_owned()));
    }

    if let Some(path) = arg("--config") {
        let label = Path::new(&path)
            .file_stem()
            .map_or_else(|| "config".to_owned(), |s| s.to_string_lossy().into_owned());
        specs.push((label, path));
    }

    Ok(specs)
}

fn build_model(label: &str, path: &str) -> Result<Model, String> {
    let env = process_env();
    let cfg =
        load_config_file(path, &env, &default_home(), true).map_err(|e| e.text().to_owned())?;
    let transport = select_transport(&cfg, None).map_err(|e| e.message)?;

    let backend = match cfg.llm_provider {
        LlmProvider::OpenAi => Backend::Chat,
        LlmProvider::Codex => Backend::Codex,
        LlmProvider::Claude | LlmProvider::OpenCode | LlmProvider::ChatGpt => Backend::Other,
    };

    Ok(Model::new(
        label,
        backend,
        transport,
        cfg.model_fast.clone(),
        cfg.model_deep.clone(),
        cfg.llm_concurrency as usize,
        u64::from(cfg.llm_timeout_ms),
    ))
}

fn print_list(convs: &[Conversation]) {
    println!("conversations: {}", convs.len());
    println!(
        "gold facts: {}",
        convs.iter().map(|c| c.gold.len()).sum::<usize>()
    );

    for arm in &ARMS {
        let state = match arm.status {
            Status::Runnable => "runnable",
            Status::NotBuilt => "not built yet",
        };
        println!("arm {:<20} {state}", arm.name);
    }

    print!("{}", render_rule());
}

async fn run_model(
    model: &Model,
    arms: &[Arm],
    convs: &[Conversation],
    n: usize,
    stats: &mut BTreeMap<(String, String), Vec<RunStats>>,
) {
    for arm in arms {
        if arm.status == Status::NotBuilt {
            print!("{}", render_not_built(&model.label, arm.name));
            continue;
        }

        let mut done: Vec<ArmRun> = Vec::new();
        for _ in 0..n {
            match run_arm(model, arm, convs).await {
                Ok(r) => done.push(r),
                Err(Skip::NotBuilt) => break,
                Err(Skip::Unsupported(why)) => {
                    print!("{}", render_skipped(&model.label, arm.name, &why));
                    break;
                }
            }
        }

        if done.is_empty() {
            continue;
        }

        print!("{}", render_table(&model.label, arm.name, &done));

        stats.insert(
            (model.label.clone(), arm.name.to_owned()),
            done.iter().map(ArmRun::run_stats).collect(),
        );
    }
}

fn print_verdicts(
    arms: &[Arm],
    labels: &[String],
    stats: &BTreeMap<(String, String), Vec<RunStats>>,
) {
    for arm in arms {
        if arm.name == DEFAULT_ARM || arm.status == Status::NotBuilt {
            continue;
        }

        let cmps: Vec<Comparison> = labels
            .iter()
            .filter_map(|label| {
                let get = |name: &str| stats.get(&(label.clone(), name.to_owned()));
                let base = match arm.kind {
                    Kind::Tools(Scope::Default) | Kind::Json => get(DEFAULT_ARM),
                    Kind::Tools(_) => get("tool-loop-chat").or_else(|| get("tool-loop-codex")),
                }?;
                let this = stats.get(&(label.clone(), arm.name.to_owned()))?;

                Some(Comparison {
                    model: label.clone(),
                    base: base.clone(),
                    arm: this.clone(),
                })
            })
            .collect();

        print!("{}", render_verdict(arm.name, &cmps, beats_default(&cmps)));
    }
}

async fn run() -> Result<(), String> {
    let convs = corpus()?;

    if flag("--list") {
        print_list(&convs);
        return Ok(());
    }

    let specs = model_specs()?;
    if specs.is_empty() {
        return Err(USAGE.to_owned());
    }

    let arms = pick(&list("--arms"))?;
    let n = runs()?;

    memory_service::tls::install_crypto_provider();

    print!("{}", render_rule());

    let mut stats: BTreeMap<(String, String), Vec<RunStats>> = BTreeMap::new();
    let mut labels: Vec<String> = Vec::new();

    for (label, path) in &specs {
        let model = build_model(label, path)?;
        run_model(&model, &arms, &convs, n, &mut stats).await;
        labels.push(label.clone());
    }

    print_verdicts(&arms, &labels, &stats);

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
