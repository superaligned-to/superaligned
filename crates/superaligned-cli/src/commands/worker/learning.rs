use std::collections::BTreeSet;
use std::path::Path;

use aclp_hooks::cloud::Learning;
use chrono::DateTime;
use serde::{Deserialize, Serialize};
use serde_json::Value;

use super::{
    SpoolStats, WorkerConfigSummary, WorkerHealth, inspect_spool, read_turns, spool_stats,
    start_hint,
};
use crate::cloud::{
    LEARNING_OFF, LEARNING_OFF_FIX, is_cloud_target, learning, learning_settings_url,
};
use crate::commands::init_wizard::login_needed;
use crate::sys::Sys;

const RETRY: &str = "run `superaligned doctor --retry` to send the failed sessions again";
const CHECK: &str = "run `superaligned doctor` to test the provider";

#[derive(Deserialize)]
struct Problem {
    at: String,
    message: String,
    #[serde(default)]
    provider: String,
}

#[derive(Default, Deserialize)]
#[serde(default)]
struct Progress {
    last_learned_at: Option<String>,
    last_problem: Option<Problem>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "snake_case")]
pub enum LearningState {
    Ok,
    Off,
    Problem,
    Stopped,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
pub struct LearningReport {
    pub state: LearningState,
    pub provider: String,
    pub last_learned_at: Option<String>,
    pub problem: Option<String>,
    pub fix: Option<String>,
    pub spool: SpoolStats,
    pub kept_sessions: usize,
    pub cloud: Option<Learning>,
}

pub const UNTIL_FIXED: &str =
    "until then: nothing is learned in the cloud, and finished sessions wait";

fn read_progress(state_dir: &Path) -> Progress {
    std::fs::read_to_string(state_dir.join("learning.json"))
        .ok()
        .and_then(|raw| serde_json::from_str(&raw).ok())
        .unwrap_or_default()
}

fn is_for_cloud(turn: &Value) -> bool {
    turn["cloud"] == true
}

fn count_kept(state_dir: &Path) -> usize {
    ["spool.jsonl", "failed.jsonl"]
        .into_iter()
        .flat_map(|name| read_turns(&state_dir.join(name), |t| !is_for_cloud(t)).0)
        .collect::<BTreeSet<_>>()
        .len()
}

fn local_fix(provider: &str, sys: &Sys) -> Option<String> {
    if let Some(cmd) = login_needed(provider, sys) {
        return Some(format!("run `{cmd}`"));
    }
    match provider {
        "cloud" => None,
        "openai" | "anthropic" => Some(format!(
            "{CHECK}, or `superaligned config learning` to change the key or the model"
        )),
        _ => Some(CHECK.to_owned()),
    }
}

pub async fn cloud_state(
    cfg: &WorkerConfigSummary,
    sys: &Sys,
) -> (Option<Learning>, Option<(String, String)>) {
    let server_url = &cfg.server_url;
    if !is_cloud_target(Some(Path::new(&sys.home)), server_url, &cfg.token) {
        let off = (LEARNING_OFF.to_owned(), LEARNING_OFF_FIX.to_owned());
        return (None, Some(off));
    }
    let settings = learning_settings_url(server_url);
    match learning(server_url, &cfg.token).await {
        Err(e) => {
            let fix = "check the connection, or run `superaligned login`".to_owned();
            (None, Some((e, fix)))
        }
        Ok(None) => {
            let msg = format!("{server_url} does not offer cloud learning");
            let fix = "choose another provider with `superaligned config learning`".to_owned();
            (None, Some((msg, fix)))
        }
        Ok(Some(l)) if l.state == "ready" => (Some(l), None),
        Ok(Some(l)) => {
            let msg = l
                .message
                .clone()
                .unwrap_or_else(|| format!("learning in the cloud is {}", l.state));
            (Some(l), Some((msg, format!("open {settings}"))))
        }
    }
}

pub async fn learning_report(
    cfg: &WorkerConfigSummary,
    health: Option<&WorkerHealth>,
    sys: &Sys,
) -> LearningReport {
    let provider = health
        .and_then(|h| h.provider.as_deref())
        .unwrap_or(&cfg.provider);
    let is_cloud = provider == "cloud";
    let (spool, kept_sessions) = if is_cloud {
        (
            spool_stats(&cfg.state_dir, is_for_cloud),
            count_kept(&cfg.state_dir),
        )
    } else {
        (inspect_spool(&cfg.state_dir), 0)
    };
    let progress = read_progress(&cfg.state_dir);
    let mut last_learned_at = progress.last_learned_at;
    let mut cloud = None;
    let mut found = progress
        .last_problem
        .filter(|p| p.provider == provider && Some(&p.at) > last_learned_at.as_ref())
        .map(|p| (p.message, local_fix(provider, sys)));
    let is_off =
        is_cloud && !is_cloud_target(Some(Path::new(&sys.home)), &cfg.server_url, &cfg.token);
    if is_cloud && !is_off {
        let (state, problem) = cloud_state(cfg, sys).await;
        let refused = found.filter(|_| spool.failed_sessions > 0);
        found = problem.map(|(msg, fix)| (msg, Some(fix))).or(refused);
        if let Some(c) = &state {
            last_learned_at.clone_from(&c.last_learned_at);
        }
        cloud = state;
    }
    let (state, problem, fix) = match found {
        _ if is_off => (
            LearningState::Off,
            Some(LEARNING_OFF.to_owned()),
            Some(LEARNING_OFF_FIX.to_owned()),
        ),
        _ if health.is_none() => (
            LearningState::Stopped,
            Some("the worker is not running".to_owned()),
            Some(start_hint(cfg, &sys.home).to_owned()),
        ),
        _ if provider == "passthrough" => {
            let fix = "run `superaligned config learning` to choose a provider";
            (LearningState::Off, None, Some(fix.to_owned()))
        }
        Some((msg, fix)) => (LearningState::Problem, Some(msg), fix),
        None => (LearningState::Ok, None, None),
    };
    let retry = (spool.failed_sessions > 0).then(|| RETRY.to_owned());
    let settings = learning_settings_url(&cfg.server_url);
    let cloud_retry = cloud
        .as_ref()
        .filter(|c| c.failed > 0)
        .map(|_| format!("open {settings} to send the sessions that failed in the cloud again"));
    let fixes: Vec<String> = fix.into_iter().chain(retry).chain(cloud_retry).collect();
    LearningReport {
        state,
        provider: provider.to_owned(),
        last_learned_at,
        problem,
        fix: (!fixes.is_empty()).then(|| fixes.join(", then ")),
        spool,
        kept_sessions,
        cloud,
    }
}

fn shown_time(at: &str) -> String {
    DateTime::parse_from_rfc3339(at).map_or_else(
        |_| at.to_owned(),
        |t| t.to_utc().format("%Y-%m-%d %H:%M UTC").to_string(),
    )
}

impl LearningReport {
    #[must_use]
    pub fn lines(&self) -> Vec<String> {
        let last = self.last_learned_at.as_deref().map_or_else(
            || "no session learned yet".to_owned(),
            |at| format!("last session learned {}", shown_time(at)),
        );
        let mut out = vec![match self.state {
            LearningState::Ok => format!("learning: on, {last}"),
            LearningState::Off => format!(
                "learning: off, {}",
                self.problem
                    .as_deref()
                    .unwrap_or("sessions are stored as written")
            ),
            LearningState::Problem => format!("learning: not working, {last}"),
            LearningState::Stopped => {
                format!("learning: stopped, the worker is not running; {last}")
            }
        }];
        let cloud = |n: fn(&Learning) -> u64| self.cloud.as_ref().map_or(0, n);
        let counts = [
            ("waiting", self.spool.spool_sessions, cloud(|c| c.waiting)),
            ("failed", self.spool.failed_sessions, cloud(|c| c.failed)),
        ];
        for (name, here, there) in counts {
            let mut parts = Vec::new();
            if here > 0 {
                parts.push(format!("{here} session(s) on this computer"));
            }
            if there > 0 {
                parts.push(format!("{there} in the cloud"));
            }
            if !parts.is_empty() {
                out.push(format!("  {name}: {}", parts.join(", ")));
            }
        }
        if self.kept_sessions > 0 {
            out.push(format!(
                "  not sent: {} session(s) from before Superaligned Cloud was chosen stay on this computer; choose a model on this computer with `superaligned config learning` to learn from them",
                self.kept_sessions
            ));
        }
        if self.state == LearningState::Problem
            && let Some(problem) = &self.problem
        {
            out.push(format!("  problem: {problem}"));
        }
        if let Some(fix) = &self.fix {
            out.push(format!("  fix: {fix}"));
        }
        if self.state == LearningState::Problem
            && self.cloud.as_ref().is_some_and(|c| c.state != "ready")
        {
            out.push(format!("  {UNTIL_FIXED}"));
        }
        out
    }
}
