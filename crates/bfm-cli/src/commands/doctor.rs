use bfm_engine::service::config::Config;
use bfm_engine::service::embeddings::{EmbeddingConfig, create_embeddings, describe_embeddings};

use crate::result::CommandResult;
use crate::sys::Sys;

pub mod harness;
pub mod storage;

use super::verify;

type Reader = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

pub struct HarnessProbe {
    pub home: String,
    pub read_text: Reader,
}

pub fn real_harness_probe(home: &str) -> HarnessProbe {
    HarnessProbe {
        home: home.to_owned(),
        read_text: Box::new(|p| std::fs::read_to_string(p).ok()),
    }
}

fn check_harness(deps: &HarnessProbe, out: &mut Vec<String>, err: &mut Vec<String>) -> bool {
    harness::check_mcp(&deps.home, &|p| (deps.read_text)(p), out, err)
}

pub fn run_harness_doctor_with(deps: &HarnessProbe) -> CommandResult {
    let mut out = Vec::new();
    let mut err = Vec::new();
    let failed = check_harness(deps, &mut out, &mut err);
    CommandResult {
        exit_code: u32::from(failed),
        out,
        err,
        linger: false,
    }
}

pub fn run_harness_doctor(sys: &Sys) -> CommandResult {
    run_harness_doctor_with(&real_harness_probe(&sys.home))
}

pub fn run_doctor_with(cfg: &Config, harness: &HarnessProbe) -> CommandResult {
    let mut out = Vec::new();
    let mut err: Vec<String> = Vec::new();
    if cfg.embedding_driver.as_str() == "none" {
        out.push("embeddings: disabled — recall falls back to lexical search alone".to_owned());
    } else {
        out.push(format!(
            "embeddings: {}",
            describe_embeddings(&embedding_config(cfg))
        ));
        out.push(verify::line(cfg, &verify::Outcome::Skipped));
    }
    let failed = check_harness(harness, &mut out, &mut err);
    CommandResult {
        exit_code: u32::from(failed),
        out,
        err,
        linger: false,
    }
}

pub fn embedding_config(cfg: &Config) -> EmbeddingConfig {
    EmbeddingConfig {
        driver: cfg.embedding_driver.as_str().to_owned(),
        base_url: cfg.embedding_base_url.clone(),
        api_key: cfg.embedding_api_key.clone(),
        model: cfg.embedding_model.clone(),
        dimensions: cfg.embedding_dimensions,
        timeout_ms: u64::from(cfg.embedding_timeout_ms),
        max_retries: bfm_engine::service::embeddings::MAX_RETRIES,
        client: None,
    }
}

async fn verify_embeddings(cfg: &Config, res: &mut CommandResult) {
    let r = match create_embeddings(embedding_config(cfg)) {
        Ok(emb) => verify::run(cfg, emb.as_deref()).await,
        Err(e) => {
            res.err.push(e.to_string());
            res.exit_code = 1;
            return;
        }
    };
    let l = verify::line(cfg, &r);
    if r.is_failed() {
        res.err.push(l);
        res.exit_code = 1;
    } else {
        res.out.push(l);
    }
}

pub async fn run_doctor_cli(cfg: &Config, argv: &[String], sys: &Sys) -> CommandResult {
    let mut res = run_doctor_with(cfg, &real_harness_probe(&sys.home));
    if argv.iter().any(|a| a == "--verify") && cfg.embedding_driver.as_str() != "none" {
        let code = res.exit_code;
        crate::emit(&res);
        res = CommandResult {
            exit_code: code,
            out: Vec::new(),
            err: Vec::new(),
            linger: false,
        };
        println!("{}", verify::disclose(cfg));
        println!("{}", verify::NO_DATA);
        verify_embeddings(cfg, &mut res).await;
    }
    let r = storage::report(cfg).await;
    res.out.extend(r.out);
    if !r.err.is_empty() {
        res.err.extend(r.err);
        res.exit_code = 1;
    }
    if cfg!(target_os = "macos") {
        let (out, err) = super::service::doctor_report(cfg, &super::service::real_ctx(sys)).await;
        res.out.extend(out);
        if !err.is_empty() {
            res.err.extend(err);
            res.exit_code = 1;
        }
    }
    res
}

#[cfg(test)]
mod tests;
