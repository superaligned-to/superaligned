#![forbid(unsafe_code)]

use std::path::PathBuf;
use std::process::ExitCode;
use std::sync::Arc;

use memory_bench::graph_bench::{Opts, run};

const USAGE: &str = "\
graph-bench --driver fs|sqlite|postgres --work DIR [--url URL] [--memories N]
            [--recalls N] [--writes N] [--graphs N]
            [--embed-url URL --embed-model MODEL]

Seeds the store with the synthetic graph corpus when it is empty, then times
recall, recall right after a write, and the graph view through the service.
Postgres uses the schema graph_bench at --url.";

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

async fn main_inner() -> Result<String, String> {
    let _ = rustls::crypto::ring::default_provider().install_default();
    let (Some(driver), Some(work)) = (arg("--driver"), arg("--work")) else {
        return Err(USAGE.to_owned());
    };
    let work = PathBuf::from(work);
    std::fs::create_dir_all(&work).map_err(|e| e.to_string())?;
    let opts = Opts {
        embed: arg("--embed-url").zip(arg("--embed-model")),
        memories: num("--memories", 26_000)?,
        recalls: num("--recalls", 100)?,
        writes: num("--writes", 50)?,
        graphs: num("--graphs", 10)?,
    };
    let t = std::time::Instant::now();
    let opened = |what: &str| {
        format!(
            "opened {what} in {:.1} ms\n",
            t.elapsed().as_secs_f64() * 1000.0
        )
    };
    match driver.as_str() {
        "fs" => {
            let s = Arc::new(memory_store::filesystem::FsStorage::new(&work));
            Ok(opened("fs") + &run(&work, s, &opts).await?)
        }
        "sqlite" => {
            let store = memory_store::sqlite::open_sqlite(&work.join("memory.sqlite"))
                .map_err(|e| e.to_string())?;
            let head = opened("sqlite");
            Ok(head + &run(&work, Arc::new(store.storage()), &opts).await?)
        }
        "postgres" => {
            let url = arg("--url").ok_or_else(|| USAGE.to_owned())?;
            let store = memory_store::postgres::open_postgres_storage(
                memory_store::postgres::PostgresOptions {
                    url,
                    schema: Some("graph_bench".to_owned()),
                    cache: None,
                },
            )
            .await
            .map_err(|e| e.to_string())?;
            let head = opened("postgres");
            Ok(head + &run(&work, Arc::new(store.storage()), &opts).await?)
        }
        _ => Err(USAGE.to_owned()),
    }
}

#[tokio::main]
async fn main() -> ExitCode {
    match main_inner().await {
        Ok(report) => {
            print!("{report}");
            ExitCode::SUCCESS
        }
        Err(err) => {
            eprintln!("{err}");
            ExitCode::from(2)
        }
    }
}
