use bfm_service::config::parse_config;
use bfm_service::embeddings::create_embeddings;
use bfm_service::llm::codex::LoginStatus;
use inquire::Confirm;
use serde_json::Value;

use super::doctor::{DoctorOpts, build_client, embedding_config};
use super::init::write_config;
use super::init_plan::{Probe, SaveChoice, save_choice};
use super::verify as vfy;
use crate::prompt::{PromptCancelled, cancelled};
use crate::result::CommandResult;
use crate::sys::Sys;

type Ask<T> = Result<T, PromptCancelled>;

fn confirm(msg: &str) -> Ask<bool> {
    cancelled(Confirm::new(msg).with_default(false).prompt())
}

pub async fn consent(
    raw: &Value,
    login: Option<&LoginStatus>,
    sys: &Sys,
) -> Ask<(Probe, SaveChoice)> {
    let declined = |p: Probe| {
        let g = save_choice(&p, false);
        (p, g)
    };
    let Ok(cfg) = parse_config(raw, &sys.env, &sys.home) else {
        return Ok(declined(Probe::Declined));
    };
    let opts = DoctorOpts {
        login: login.cloned(),
        ollama_keep_alive: true,
        ..DoctorOpts::default()
    };
    let items = vfy::items(&cfg);
    for l in vfy::disclose(&cfg, &items, false, &opts).await {
        println!("{l}");
    }
    let n = vfy::total_calls(&items);
    if !confirm(&format!("Send these {n} synthetic checks now?"))? {
        return Ok(declined(Probe::Declined));
    }
    let emb = create_embeddings(embedding_config(&cfg)).ok().flatten();
    let deps = vfy::Deps {
        opts: &opts,
        client: &build_client,
        emb: emb.as_deref(),
    };
    let run = vfy::run(&cfg, items, false, &deps).await;
    let (mut out, mut err) = (Vec::new(), Vec::new());
    run.report(&mut out, &mut err);
    for l in out.iter().chain(&err) {
        println!("{l}");
    }
    if !run.failed() {
        return Ok(declined(Probe::Passed));
    }
    let p = Probe::Failed(vfy::kinds(&run.res));
    let g = save_choice(&p, confirm("Save anyway?")?);
    Ok((p, g))
}

pub fn save(g: &SaveChoice, target: &str, cfg: &Value, home: &str) -> Result<bool, String> {
    if !g.save {
        return Ok(false);
    }
    write_config(target, cfg, home)?;
    Ok(true)
}

pub fn unsaved(target: &str) -> CommandResult {
    CommandResult::fail(vec![format!(
        "nothing was written to {target}: verification failed and the config was not saved"
    )])
}
