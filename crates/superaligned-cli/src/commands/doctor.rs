use bfm_engine::core::compat::Env;
use bfm_engine::service::config::Config;

use crate::args::has;
use crate::result::CommandResult;
use crate::sys::Sys;

pub mod harness;
pub mod storage;

type Reader = Box<dyn Fn(&str) -> Option<String> + Send + Sync>;

pub struct HarnessProbe {
    pub home: String,
    pub env: Env,
    pub read_text: Reader,
}

pub fn real_harness_probe(home: &str, env: &Env) -> HarnessProbe {
    HarnessProbe {
        home: home.to_owned(),
        env: env.clone(),
        read_text: Box::new(|p| std::fs::read_to_string(p).ok()),
    }
}

fn check_harness(deps: &HarnessProbe, out: &mut Vec<String>, err: &mut Vec<String>) -> bool {
    harness::check_mcp(&deps.home, &deps.env, &|p| (deps.read_text)(p), out, err)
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
    run_harness_doctor_with(&real_harness_probe(&sys.home, &sys.env))
}

pub fn run_doctor_with(_cfg: &Config, harness: &HarnessProbe) -> CommandResult {
    run_harness_doctor_with(harness)
}

pub async fn run_doctor_cli(cfg: &Config, argv: &[String], sys: &Sys) -> CommandResult {
    let fix = has(argv, "--fix");
    let mut res = run_doctor_with(cfg, &real_harness_probe(&sys.home, &sys.env));
    let r = storage::report(cfg, &sys.home, fix).await;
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
