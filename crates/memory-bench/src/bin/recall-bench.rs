#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;
use std::time::{SystemTime, UNIX_EPOCH};

use memory_bench::recall_bench::{
    Prompt, dump_line, ids_of, open_bench, read_prompts, replay, stage_corpus,
};
use memory_core::temporal::iso_instant;
use memory_service::service::Clock;

const USAGE: &str = "\
recall-bench --corpus DIR --work DIR [--namespace NS] [--model ID] [--dims N]
             [--count N] [--warmup N] [--timeout-ms N] [--compare 1]
             [--now-ms N] [--dump FILE] [--write-every N]

Copies the corpus (memories/, vectors.jsonl, aliases.jsonl) into a fresh work
dir, opens the service over it with deterministic hash embeddings, and replays
the corpus' recall-journal.jsonl prompts. Prints per-stage p50/p95/max/mean.
--compare 1 also runs the rebuild-per-call reference for each prompt and
checks the results are identical. --now-ms pins the clock; --dump writes each
result (selected ids, ranked scores, context) as one JSON line, so two builds
replayed with the same --now-ms can be diffed. --write-every N writes one
memory through the service before every Nth prompt, so the next recall pays
for the projection rebuild.";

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

async fn run() -> Result<bool, String> {
    let (Some(corpus), Some(work)) = (arg("--corpus"), arg("--work")) else {
        return Err(USAGE.to_owned());
    };
    let corpus = PathBuf::from(corpus);
    let work = PathBuf::from(work);
    let ns = arg("--namespace").unwrap_or_else(|| "team".to_owned());
    let model = arg("--model").unwrap_or_else(|| "qwen3-embedding:0.6b".to_owned());
    let dims = num("--dims", 1024)? as u32;
    let warmup = num("--warmup", 1)?;
    let limit = num("--timeout-ms", 8000)? as f64;
    let compare = arg("--compare").is_some_and(|v| v == "1");
    let mut prompts: Vec<Prompt> = read_prompts(&corpus.join("recall-journal.jsonl"))?;
    if let Some(n) = arg("--count") {
        let n: usize = n
            .parse()
            .map_err(|_| "--count expects a number".to_owned())?;
        prompts.truncate(n);
    }
    let t = std::time::Instant::now();
    stage_corpus(&corpus, &work, &ns)?;
    println!(
        "staged {} into {} in {:.1}s",
        corpus.display(),
        work.display(),
        t.elapsed().as_secs_f64()
    );
    let pinned = num("--now-ms", 0)? as f64;
    let ms = if pinned > 0.0 {
        pinned
    } else {
        SystemTime::now()
            .duration_since(UNIX_EPOCH)
            .map_or(0.0, |d| d.as_millis() as f64)
    };
    let clock = if compare || pinned > 0.0 {
        Clock {
            mono_ms: Clock::system().mono_ms,
            ..Clock::fixed(&iso_instant(ms).unwrap_or_default(), ms)
        }
    } else {
        Clock::system()
    };
    let bench = open_bench(&work, &ns, &model, dims, clock).await?;
    if compare {
        let mut same = 0usize;
        let mut same_ids = 0usize;
        for (i, p) in prompts.iter().enumerate() {
            let access = bench.access_context();
            let out = bench
                .svc
                .recall(&access, &bench.recall_in(p))
                .await
                .map_err(|e| format!("prompt {i}: {e}"))?;
            let refr = bench.reference(p, ms).await?;
            if ids_of(&out.result) == ids_of(&refr) {
                same_ids += 1;
            }
            if out.result == refr {
                same += 1;
            } else {
                println!(
                    "prompt {i} differs: {:?}",
                    p.text.chars().take(60).collect::<String>()
                );
            }
        }
        println!(
            "compare: {same}/{} identical results (context, ids, trace scores), {same_ids}/{} identical selectedIds",
            prompts.len(),
            prompts.len()
        );
        return Ok(same == prompts.len());
    }
    let wall = std::time::Instant::now();
    let run = replay(&bench, &prompts, warmup, limit, num("--write-every", 0)?).await?;
    let recorded = run
        .results
        .iter()
        .filter(|(i, r)| ids_of(r) == prompts[*i].selected)
        .count();
    println!(
        "replayed {} prompts ({} warmup) in {:.1}s; {} over {limit} ms; {recorded} match the recorded selectedIds (hash embeddings, informational)",
        prompts.len(),
        warmup.min(prompts.len()),
        wall.elapsed().as_secs_f64(),
        run.over
    );
    print!("{}", run.timings.render());
    if let Some(path) = arg("--dump") {
        let body: Vec<String> = run.results.iter().map(|(i, r)| dump_line(*i, r)).collect();
        std::fs::write(&path, body.join("\n") + "\n").map_err(|e| format!("{path}: {e}"))?;
    }
    Ok(true)
}

#[tokio::main]
async fn main() -> ExitCode {
    match run().await {
        Ok(true) => ExitCode::SUCCESS,
        Ok(false) => ExitCode::FAILURE,
        Err(err) => {
            eprintln!("{err}");
            ExitCode::from(2)
        }
    }
}
