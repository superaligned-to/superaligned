use rprompts::{OptionItem, PromptError, TerminalIo, confirm, multiselect, select};
#[cfg(unix)]
use rprompts::{cancel, log, outro, spinner};
use superaligned_engine::core::compat::Env;
#[cfg(unix)]
use superaligned_migrate::MigrateEvent;

#[cfg(unix)]
use crate::cloud::{self, Bearer, CloudProfile, SESSION_ENDED, same_cloud_origin};
#[cfg(unix)]
use crate::commands::auth::run_login;
use crate::commands::init::WorkerProviderChoice;
#[cfg(unix)]
use crate::commands::init::{CloudSetup, worker_is_passthrough};
use crate::commands::init_wizard::{
    CloudOffer, ProviderProbes, prompt_install_service_for, prompt_worker_provider,
};
#[cfg(unix)]
use crate::commands::init_wizard::{
    START_WORKER, WORKER_OFF, ask, cloud_offer, detect_harnesses, probe_providers_live,
    signed_out_hint, silent_exit, verify_worker, warn_worker_down, worker_and_agents,
};
#[cfg(unix)]
use crate::commands::use_mode::{
    CloudSwitchOptions, connected_harnesses, is_loopback_url_reachable, local_target_for,
    sign_in_steps, switch_to_cloud,
};
#[cfg(unix)]
use crate::commands::worker::{cloud_state, load_worker_config_summary_for};
#[cfg(unix)]
use crate::commands::{install, migrate, service};
#[cfg(unix)]
use crate::harness::aclp::{
    aclp_endpoint, read_worker_aclp_listen_address, read_worker_aclp_port, read_worker_aclp_token,
};
use crate::harness::detect::HarnessStatus;
#[cfg(unix)]
use crate::harness::detect::display_name;
#[cfg(unix)]
use crate::result::CommandResult;
#[cfg(unix)]
use crate::sys::Sys;

#[cfg(unix)]
const COPY_LATER: &str = "superaligned use cloud --copy";

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Place {
    Computer,
    Cloud,
}

pub struct CloudQuestions<'a> {
    pub new_memories: usize,
    pub service: bool,
    pub provider: bool,
    pub offer: Option<&'a CloudOffer>,
    pub harnesses: &'a [HarnessStatus],
    pub any_connected: bool,
}

#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct CloudPlan {
    pub copy: bool,
    pub install_service: bool,
    pub provider: Option<WorkerProviderChoice>,
    pub harnesses: Vec<&'static str>,
}

pub fn prompt_place<IO: TerminalIo + ?Sized>(
    io: &mut IO,
    current: Place,
    account: Option<&str>,
) -> Result<Place, PromptError> {
    let cloud_hint = account.map_or_else(
        || "one memory on all your computers · sign in".to_owned(),
        |email| format!("signed in as {email}"),
    );
    select("Where should your agents keep their memory?")
        .initial_value(current)
        .option(OptionItem::new(Place::Computer, "This computer").hint("no account"))
        .option(OptionItem::new(Place::Cloud, "Superaligned Cloud").hint(cloud_hint))
        .interact_with(io)
}

pub fn prompt_after_failed_sign_in<IO: TerminalIo + ?Sized>(
    io: &mut IO,
) -> Result<Place, PromptError> {
    select("The cloud is not set up yet")
        .option(OptionItem::new(Place::Cloud, "Try again"))
        .option(OptionItem::new(Place::Computer, "Use this computer").hint("no account"))
        .interact_with(io)
}

pub fn prompt_cloud_plan<IO: TerminalIo + ?Sized>(
    io: &mut IO,
    ask: &CloudQuestions<'_>,
    env: &Env,
    probes: &ProviderProbes,
) -> Result<CloudPlan, PromptError> {
    let copy = ask.new_memories > 0
        && confirm(format!(
            "Copy {} from this computer to the cloud",
            memories(ask.new_memories)
        ))
        .initial_value(true)
        .interact_with(io)?;
    let install_service = ask.service
        && prompt_install_service_for(
            io,
            "Keep the worker running in the background",
            std::env::consts::OS,
            env,
        )?;
    let provider = if ask.provider {
        Some(prompt_worker_provider(io, probes, ask.offer)?)
    } else {
        None
    };
    let harnesses = if ask.harnesses.is_empty() {
        Vec::new()
    } else {
        let title = if ask.any_connected {
            "Connect more agents"
        } else {
            "Connect agents"
        };
        multiselect(title)
            .options(ask.harnesses.iter().map(|h| OptionItem::new(h.id, h.name)))
            .initial_values(ask.harnesses.iter().map(|h| h.id))
            .required(false)
            .interact_with(io)?
    };
    Ok(CloudPlan {
        copy,
        install_service,
        provider,
        harnesses,
    })
}

fn memories(n: usize) -> String {
    if n == 1 {
        "1 memory".to_owned()
    } else {
        format!("{n} memories")
    }
}

#[cfg(unix)]
fn login_args(setup: &CloudSetup) -> Vec<String> {
    let mut args = Vec::new();
    for (flag, val) in [("--url", &setup.url), ("--token", &setup.token)] {
        if let Some(val) = val {
            args.extend([flag.to_owned(), val.clone()]);
        }
    }
    for (flag, on) in [
        ("--token-stdin", setup.token_stdin),
        ("--no-browser", setup.no_browser),
    ] {
        if on {
            args.push(flag.to_owned());
        }
    }
    args
}

#[cfg(unix)]
pub(crate) async fn sign_in(setup: &CloudSetup, sys: &Sys) -> Result<CloudProfile, String> {
    let saved = cloud::load(&sys.home);
    let was_active = saved.as_ref().is_some_and(|p| p.active);
    let new_key = setup.token.is_some() || setup.token_stdin;
    let known = saved.filter(|p| {
        !new_key
            && setup
                .url
                .as_deref()
                .is_none_or(|url| same_cloud_origin(url, &p.url))
    });
    if let Some(profile) = known {
        let check_url = cloud::canonical_cloud_url(&profile.url);
        let token = Bearer::for_url(&sys.home, &check_url);
        match cloud::learning(&check_url, &token).await {
            Ok(_) => return Ok(profile),
            Err(e) if e != SESSION_ENDED => {
                return Err(format!("{check_url} did not answer: {e}"));
            }
            Err(_) => {}
        }
    }
    let _ = log::step("Sign in to Superaligned Cloud (Ctrl+C to go back)");
    let args = login_args(setup);
    let login = tokio::select! {
        res = run_login(&args, sys) => res,
        _ = tokio::signal::ctrl_c() => return Err("Sign-in canceled".to_owned()),
    };
    if login.exit_code != 0 {
        return Err(login.err.join("; "));
    }
    cloud::set_active(&sys.home, was_active)?.ok_or_else(|| "The sign-in was not saved".to_owned())
}

#[cfg(unix)]
async fn new_local_memories(cloud_url: &str, sys: &Sys) -> Result<usize, String> {
    let Some((local_url, _)) = local_target_for(None, sys) else {
        return Ok(0);
    };
    if !is_loopback_url_reachable(&local_url) {
        return Err(format!("the local server at {local_url} is not running"));
    }
    let found = migrate::plan_local_to_cloud(cloud_url, None, sys).await?;
    Ok(found.plan.total_new_entities() + found.plan.total_new_memories())
}

#[cfg(unix)]
async fn copy_memories(cloud_url: &str, sys: &Sys) {
    let mut s = spinner();
    s.start("Copying memories");
    let msg = s.message_handle();
    let copied = migrate::migrate_local_to_cloud_for_use(cloud_url, None, sys, |ev| {
        if let MigrateEvent::BatchProgress {
            processed, total, ..
        } = ev
        {
            msg.set(format!("Copying memories · {processed} of {total}"));
        }
    })
    .await;
    match copied {
        Ok(r) => s.stop(format!(
            "Copied {}. The originals stay on this computer.",
            memories(r.entities_created + r.memories_created)
        )),
        Err(e) => s.error(format!("Memories not copied: {e}. Try again: {COPY_LATER}")),
    }
}

#[cfg(unix)]
async fn start_worker(install: bool, sys: &Sys) -> bool {
    let installed = service::services_installed(sys).1;
    if !installed && !install {
        return false;
    }
    let mut s = spinner();
    s.start("Starting the worker");
    let done = if installed {
        service::restart_worker_or_migrate(None, sys).await
    } else {
        service::command_ok(service::run_cloud_worker_service(&["install".to_owned()], sys).await)
    };
    match done {
        Ok(()) => s.stop("Worker started"),
        Err(e) => s.error(format!("Worker not started: {e}")),
    }
    true
}

#[cfg(unix)]
pub(crate) async fn run(profile: &CloudProfile, setup: &CloudSetup, sys: &Sys) -> CommandResult {
    let account = profile.user_email.as_deref().unwrap_or(&profile.url);
    let mut s = spinner();
    s.start("Checking this computer");
    let connected = connected_harnesses(sys);
    let more: Vec<HarnessStatus> = detect_harnesses(sys)
        .into_iter()
        .filter(|h| !setup.no_connect && h.found && !connected.contains(&h.id))
        .collect();
    let (offer, probes, local) = tokio::join!(
        cloud_offer(&profile.url, sys),
        probe_providers_live(&sys.home, &sys.env),
        new_local_memories(&profile.url, sys),
    );
    s.stop(format!("Signed in as {account}"));
    if let Err(e) = &local
        && !profile.active
    {
        let _ = log::warn(format!(
            "Local memories cannot be copied now: {e}. Later: {COPY_LATER}"
        ));
    }

    let questions = CloudQuestions {
        new_memories: local.unwrap_or(0),
        service: !setup.no_service
            && service::worker_service_supported()
            && !service::services_installed(sys).1,
        provider: setup.provider.is_none() && (setup.force || worker_is_passthrough(&sys.home)),
        offer: offer.as_ref(),
        harnesses: &more,
        any_connected: !connected.is_empty(),
    };
    let plan = match ask(|io| prompt_cloud_plan(io, &questions, &sys.env, &probes)) {
        Ok(plan) => plan,
        Err(res) => return res,
    };

    let opts = CloudSwitchOptions {
        no_connect: setup.no_connect,
        no_instructions: setup.no_instructions,
        provider_choice: setup.provider.clone().or_else(|| plan.provider.clone()),
        harness_model: setup.harness_model.clone(),
        force_worker_config: setup.force,
        ..CloudSwitchOptions::default()
    };
    let moved = match switch_to_cloud(&opts, None, sys).await {
        Ok(moved) => moved,
        Err(res) => {
            let _ = log::error(res.err.join("; "));
            let _ = cancel("Setup failed. Your agents were not moved.");
            return silent_exit(1);
        }
    };
    let warned = match &plan.provider {
        Some(WorkerProviderChoice::Harness(name)) => signed_out_hint(name, sys),
        _ => None,
    };
    for line in moved.out.iter().filter(|l| Some(*l) != warned.as_ref()) {
        let _ = log::step(line);
    }

    let kept: Vec<&str> = connected
        .iter()
        .copied()
        .filter(|id| moved.reconnected.iter().any(|r| r == id))
        .collect();
    let mut agents: Vec<&str> = kept
        .iter()
        .map(|id| display_name(id).unwrap_or(id))
        .collect();
    let mut signing_in = if profile.active { Vec::new() } else { kept };
    if !profile.active && !agents.is_empty() {
        let _ = log::success(format!("Moved to the cloud: {}", agents.join(", ")));
    }
    for id in &plan.harnesses {
        let mut args = vec![(*id).to_owned()];
        if setup.no_instructions {
            args.push("--no-rules".to_owned());
        }
        let res = install::run_install(None, &args, sys);
        let name = display_name(id).unwrap_or(id);
        if res.exit_code == 0 {
            agents.push(name);
            signing_in.push(id);
        } else {
            let _ = log::warn(format!("Could not connect {name}: {}", res.err.join("; ")));
        }
    }

    let has_service = start_worker(plan.install_service, sys).await;
    if plan.copy {
        copy_memories(&profile.url, sys).await;
    }

    let worker_cfg = load_worker_config_summary_for(sys).ok();
    if let Some(cfg) = worker_cfg.as_ref().filter(|c| c.provider == "cloud")
        && let Some((problem, fix)) = cloud_state(cfg, sys).await.1
    {
        let _ = log::warn(format!("Learning is not ready: {problem}\n{fix}"));
    }
    let endpoint = aclp_endpoint(
        &read_worker_aclp_listen_address(&sys.home),
        read_worker_aclp_port(&sys.home),
    );
    let token = read_worker_aclp_token(&sys.home, &sys.env);
    let verified = verify_worker(&endpoint, token.as_deref(), has_service).await;
    let _ = log::step(format!("Memory   {}  {account}", profile.url));
    for line in worker_and_agents(
        &endpoint,
        worker_cfg.as_ref().map_or("", |c| c.provider.as_str()),
        &agents,
        &verified,
        rprompts::use_color(),
    ) {
        let _ = log::step(line);
    }
    if !verified.worker_ok && has_service {
        warn_worker_down(sys);
    } else if !verified.worker_ok {
        let _ = log::warn(WORKER_OFF);
        let _ = log::step(START_WORKER);
    } else if !has_service && (!profile.active || plan.provider.is_some()) {
        let _ = log::warn("Restart superaligned-worker so it uses the cloud.");
    }
    let steps: Vec<String> = sign_in_steps(signing_in)
        .into_iter()
        .map(|(name, how)| format!("{name:<14} {how}"))
        .collect();
    if !steps.is_empty() {
        let _ = log::info(format!(
            "Sign in once in each agent, if you have not yet\n{}",
            steps.join("\n")
        ));
    }
    let changed = !profile.active || !plan.harnesses.is_empty();
    let _ = outro(if agents.is_empty() || !changed {
        "Ready. Try: superaligned recall \"what are we working on?\""
    } else {
        "Ready. Restart open agents so they use the cloud."
    });
    CommandResult::ok(Vec::new())
}

#[cfg(test)]
mod tests {
    use rprompts::TestIo;

    use super::*;

    const DOWN: &str = "\x1b[B";

    fn harness(id: &'static str, name: &'static str) -> HarnessStatus {
        HarnessStatus {
            id,
            name,
            found: true,
            registered: false,
            mcp: true,
            has_hook: true,
            mcp_connected: false,
            hook_connected: false,
        }
    }

    fn place(keys: &str, current: Place, account: Option<&str>) -> (Option<Place>, String) {
        let mut io = TestIo::new(keys.as_bytes());
        let picked = prompt_place(&mut io, current, account).ok();
        (picked, io.plain_output())
    }

    #[test]
    fn enter_keeps_the_place_in_use_and_the_arrow_changes_it() {
        assert_eq!(place("\r", Place::Computer, None).0, Some(Place::Computer));
        assert_eq!(place("\r", Place::Cloud, None).0, Some(Place::Cloud));
        let down = format!("{DOWN}\r");
        assert_eq!(place(&down, Place::Computer, None).0, Some(Place::Cloud));
    }

    #[test]
    fn a_saved_account_is_named_before_it_is_used() {
        let (_, shown) = place("\r", Place::Cloud, Some("me@example.com"));
        assert!(shown.contains("signed in as me@example.com"), "{shown}");
    }

    #[test]
    fn a_failed_sign_in_can_end_on_this_computer() {
        let mut io = TestIo::new(format!("{DOWN}\r").into_bytes());
        let picked = prompt_after_failed_sign_in(&mut io).ok();
        assert_eq!(picked, Some(Place::Computer));
    }

    #[test]
    fn a_computer_that_is_already_set_up_is_asked_nothing() {
        let mut io = TestIo::new(Vec::new());
        let plan = prompt_cloud_plan(
            &mut io,
            &CloudQuestions {
                new_memories: 0,
                service: false,
                provider: false,
                offer: None,
                harnesses: &[],
                any_connected: true,
            },
            &Env::new(),
            &ProviderProbes::default(),
        );
        assert_eq!(plan.ok(), Some(CloudPlan::default()));
        assert_eq!(io.output(), "");
    }

    #[test]
    fn new_agents_are_preselected_and_local_memories_can_stay_behind() {
        let more = [harness("codex", "Codex"), harness("cursor", "Cursor")];
        let questions = CloudQuestions {
            new_memories: 227,
            service: false,
            provider: false,
            offer: None,
            harnesses: &more,
            any_connected: true,
        };
        for (keys, copy) in [("\r\r", true), ("n\r\r", false)] {
            let mut io = TestIo::new(keys.as_bytes());
            let plan =
                prompt_cloud_plan(&mut io, &questions, &Env::new(), &ProviderProbes::default());
            assert_eq!(
                plan.ok(),
                Some(CloudPlan {
                    copy,
                    harnesses: vec!["codex", "cursor"],
                    ..CloudPlan::default()
                }),
                "{keys:?}"
            );
            assert!(io.plain_output().contains("227 memories"));
        }
    }

    #[cfg(unix)]
    fn signed_in_home(tag: &str, url: &str, active: bool) -> Sys {
        let dir =
            std::env::temp_dir().join(format!("sa-cloud-wizard-{tag}-{}", uuid::Uuid::new_v4()));
        let _ = std::fs::create_dir_all(&dir);
        let home = dir.to_string_lossy().into_owned();
        crate::commands::test_cloud::sign_in(
            &home,
            url,
            "refresh-0",
            aclp_hooks::cloud::now_secs() + 3000,
        );
        cloud::set_active(&home, active).unwrap_or_else(|e| panic!("{e}"));
        Sys {
            cwd: home.clone(),
            home,
            env: Env::new(),
        }
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_session_that_still_works_is_used_without_a_new_sign_in() {
        let stub = crate::commands::test_http::serve(|req| {
            if req.starts_with("GET /v1/learning ") {
                (200, "{\"state\":\"ready\"}".to_owned())
            } else {
                (404, "{}".to_owned())
            }
        })
        .await;
        let sys = signed_in_home("known", &stub.url, false);
        let setup = CloudSetup {
            url: Some(format!("{}/", stub.url)),
            ..CloudSetup::default()
        };
        let profile = sign_in(&setup, &sys)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(
            (profile.token.as_str(), profile.active),
            ("access-0", false)
        );
        assert!(
            stub.requests()
                .iter()
                .all(|r| r.starts_with("GET /v1/learning "))
        );
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn an_ended_session_signs_in_again_and_leaves_the_mode_alone() {
        let (cloud, stub) = crate::commands::test_cloud::FakeCloud::start().await;
        cloud.accept_only("nothing");
        let sys = signed_in_home("ended", &stub.url, false);
        cloud
            .known_client
            .store(true, std::sync::atomic::Ordering::SeqCst);
        let mut stale = cloud::load(&sys.home).unwrap_or_default();
        stale.refresh_token = Some("refresh-gone".to_owned());
        cloud::save(&sys.home, &stale).unwrap_or_else(|e| panic!("{e}"));
        let setup = CloudSetup {
            no_browser: true,
            ..CloudSetup::default()
        };
        let profile = sign_in(&setup, &sys)
            .await
            .unwrap_or_else(|e| panic!("{e}"));
        assert_ne!(profile.token, "access-0");
        assert!(!profile.active);
        let _ = std::fs::remove_dir_all(&sys.home);
    }

    #[cfg(unix)]
    #[tokio::test]
    async fn a_cloud_that_does_not_answer_keeps_the_saved_session() {
        let sys = signed_in_home("down", "http://127.0.0.1:1", true);
        let why = sign_in(&CloudSetup::default(), &sys)
            .await
            .err()
            .unwrap_or_default();
        assert!(
            why.starts_with("http://127.0.0.1:1 did not answer"),
            "{why}"
        );
        assert!(cloud::active(&sys.home).is_some());
        let _ = std::fs::remove_dir_all(&sys.home);
    }
}
