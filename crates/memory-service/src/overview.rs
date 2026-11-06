use std::collections::{BTreeMap, BTreeSet};
use std::path::Path;

use memory_core::digest::ingest_summary::{
    JournalEntry as SummaryEntry, SummaryInput, TimeWindow, summarize_ingest, window_bounds,
};
use memory_core::graph::traverse::GraphView;
use memory_core::graph::types::edge_id;
use memory_core::js_json::JsonValue;
use memory_store::port::{StorageLike, StoreError};
use serde::Serialize;

use crate::agent_identity::AgentIdentity;
use crate::alarm::{cooldowns_for, read_namespace_alarm_state};
use crate::ingest_journal::JournalEntry;
use crate::janitor::ledger::{LedgerEntry, read_ledger};
use crate::janitor::proposals::{JanitorProposal, read_proposal};
use crate::memory_summary::MemorySummary;
use crate::token_usage::TokenUsageMap;
use crate::usage::{UsageReport, cached_usage};
use crate::{iso_instant, parse_instant};

const HOUR_MS: f64 = 3_600_000.0;
const DAY_MS: f64 = 86_400_000.0;
const WINDOW_HOURS: f64 = 24.0;
const BASELINE_DAYS: f64 = 7.0;
const SERIES_DAYS: f64 = 14.0;

#[derive(Clone, Debug, PartialEq, Eq, Serialize)]
#[serde(rename_all = "lowercase")]
pub enum AgentState {
    Live,
    Silent,
    Never,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct OverviewAgent {
    pub agent: AgentIdentity,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub last_used_at: Option<String>,
    pub state: AgentState,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct NeedsYouItem {
    pub kind: &'static str,
    pub count: f64,
    pub text: String,
    pub view: &'static str,
    pub query: BTreeMap<String, String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct DayCounts {
    pub arrived: f64,
    pub kept: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct OverviewDay {
    pub day: String,
    pub arrived: f64,
    pub kept: f64,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(tag = "state", rename_all = "lowercase")]
pub enum JanitorSummary {
    Never,
    #[serde(rename_all = "camelCase")]
    Ran {
        run: Box<LedgerEntry>,
        pending_actions: usize,
    },
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct StorageView {
    #[serde(flatten)]
    pub usage: UsageReport,
    pub connections: usize,
}

#[derive(Clone, Debug, PartialEq, Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Overview {
    pub namespace: String,
    pub last_write_at: Option<String>,
    pub today: DayCounts,
    pub week_average: DayCounts,
    pub janitor: JanitorSummary,
    pub agents: Vec<OverviewAgent>,
    pub needs_you: Vec<NeedsYouItem>,
    pub days: Vec<OverviewDay>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub memories: Option<MemorySummary>,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub storage: Option<StorageView>,
}

impl Overview {
    pub fn to_json(&self) -> JsonValue {
        let line = serde_json::to_string(self).unwrap_or_default();
        JsonValue::from_json_str(&line).unwrap_or(JsonValue::Null)
    }
}

pub struct OverviewInput {
    pub namespace: String,
    pub now_ms: f64,
    pub entries: Vec<JournalEntry>,
    pub memory_write_at: Option<String>,
    pub ledger: Option<LedgerEntry>,
    pub proposal: Option<JanitorProposal>,
    pub agents: Vec<AgentIdentity>,
    pub usage: TokenUsageMap,
    pub silence_hours: f64,
    pub alarms_fired_at: Vec<String>,
    pub alarm_errors: Vec<(String, String)>,
}

fn plural(n: f64, word: &str) -> String {
    format!(
        "{} {word}{}",
        JsonValue::Number(n).to_json_string(),
        if n == 1.0 { "" } else { "s" }
    )
}

fn ms_of(at: &str) -> f64 {
    parse_instant(at).unwrap_or(f64::NAN)
}

fn agent_of(
    agent: &AgentIdentity,
    usage: &TokenUsageMap,
    now_ms: f64,
    silence: f64,
) -> OverviewAgent {
    let last = usage.get(&agent.id);
    let used = last.map_or(f64::NAN, |at| ms_of(at));
    let state = if used.is_nan() {
        AgentState::Never
    } else if now_ms - used > silence * HOUR_MS {
        AgentState::Silent
    } else {
        AgentState::Live
    };
    OverviewAgent {
        agent: agent.clone(),
        last_used_at: last.cloned(),
        state,
    }
}

fn pending_of(proposal: Option<&JanitorProposal>) -> usize {
    let Some(proposal) = proposal else {
        return 0;
    };
    proposal
        .actions
        .iter()
        .filter(|action| !proposal.applied.contains(&action.id))
        .count()
}

fn summary_entries(entries: &[JournalEntry]) -> Vec<SummaryEntry> {
    entries
        .iter()
        .map(|entry| SummaryEntry {
            at: entry.at.clone(),
            stage: entry.stage.clone(),
            verdict: entry.verdict.clone(),
            facts: entry.facts.map(|n| n as f64),
            error: entry.error.clone().map(JsonValue::String),
        })
        .collect()
}

fn days_of(entries: &[SummaryEntry], now_ms: f64, baseline: &TimeWindow) -> Vec<OverviewDay> {
    let from = (now_ms / DAY_MS).floor() * DAY_MS - (SERIES_DAYS - 1.0) * DAY_MS;
    let span = TimeWindow {
        from: iso_instant(from).unwrap_or_default(),
        to: iso_instant(now_ms).unwrap_or_default(),
    };
    let wide = summarize_ingest(&SummaryInput {
        entries: entries.to_vec(),
        window: span,
        baseline: baseline.clone(),
        dropped_appends: 0.0,
    });
    wide.written_per_day
        .iter()
        .enumerate()
        .map(|(i, (day, written))| OverviewDay {
            day: day.clone(),
            arrived: wide.observed_per_day.get(i).map_or(0.0, |(_, n)| *n),
            kept: *written,
        })
        .collect()
}

fn newest(a: Option<String>, b: Option<String>) -> Option<String> {
    match (a, b) {
        (None, other) | (other, None) => other,
        (Some(a), Some(b)) => Some(if ms_of(&b) > ms_of(&a) { b } else { a }),
    }
}

pub fn summarize_overview(input: &OverviewInput) -> Overview {
    let bounds = window_bounds(input.now_ms, WINDOW_HOURS, BASELINE_DAYS);
    let (window, baseline) = (bounds.window, bounds.baseline);
    let entries = summary_entries(&input.entries);
    let run = |win: &TimeWindow| {
        summarize_ingest(&SummaryInput {
            entries: entries.clone(),
            window: win.clone(),
            baseline: baseline.clone(),
            dropped_appends: 0.0,
        })
    };
    let day = run(&window);
    let week = run(&baseline);
    let all_time = TimeWindow {
        from: iso_instant(0.0).unwrap_or_default(),
        to: window.to.clone(),
    };
    let journal_write = run(&all_time);

    let agents: Vec<OverviewAgent> = input
        .agents
        .iter()
        .map(|agent| agent_of(agent, &input.usage, input.now_ms, input.silence_hours))
        .collect();

    let pending = pending_of(input.proposal.as_ref());
    let janitor = match &input.ledger {
        None => JanitorSummary::Never,
        Some(run) => JanitorSummary::Ran {
            run: Box::new(run.clone()),
            pending_actions: pending,
        },
    };

    let from_ms = ms_of(&window.from);
    let in_window = |at: &str| {
        let time = ms_of(at);
        time >= from_ms && time < input.now_ms
    };
    let refused = input
        .entries
        .iter()
        .filter(|e| {
            in_window(&e.at)
                && !e.is_stage_error()
                && e.stage == "persist"
                && e.verdict.as_deref() != Some("written")
                && e.verdict.as_deref() != Some("kept_by_operator")
        })
        .count() as f64;
    let alarms = input
        .alarms_fired_at
        .iter()
        .filter(|at| in_window(at))
        .count() as f64;

    let mut needs_you: Vec<NeedsYouItem> = Vec::new();
    let query = |pairs: &[(&str, &str)]| -> BTreeMap<String, String> {
        pairs
            .iter()
            .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()))
            .collect()
    };
    for agent in &agents {
        if agent.state != AgentState::Silent {
            continue;
        }
        let used = agent.last_used_at.as_deref().map_or(f64::NAN, ms_of);
        let hours = ((input.now_ms - used) / HOUR_MS).floor();
        needs_you.push(NeedsYouItem {
            kind: "silent_agent",
            count: 1.0,
            text: format!(
                "{} silent for {}",
                agent
                    .agent
                    .display_label
                    .as_deref()
                    .unwrap_or(&agent.agent.id),
                plural(hours, "hour")
            ),
            view: "agents",
            query: query(&[("agentId", &agent.agent.id)]),
        });
    }
    if let Some(proposal) = &input.proposal
        && pending > 0
    {
        needs_you.push(NeedsYouItem {
            kind: "proposals_pending",
            count: pending as f64,
            text: format!("{} await apply", plural(pending as f64, "janitor action")),
            view: "janitor",
            query: query(&[("runId", &proposal.run_id)]),
        });
    }
    if refused > 0.0 {
        needs_you.push(NeedsYouItem {
            kind: "refused_today",
            count: refused,
            text: format!("{} refused today", plural(refused, "fact")),
            view: "pipeline",
            query: query(&[("section", "refused")]),
        });
    }
    if day.stage_errors > 0.0 {
        needs_you.push(NeedsYouItem {
            kind: "stage_error",
            count: day.stage_errors,
            text: format!("{} today", plural(day.stage_errors, "stage error")),
            view: "pipeline",
            query: query(&[("section", "journal"), ("stage", "error")]),
        });
    }
    if alarms > 0.0 {
        needs_you.push(NeedsYouItem {
            kind: "alarm_fired",
            count: alarms,
            text: format!("{} fired today", plural(alarms, "alarm")),
            view: "pipeline",
            query: query(&[("section", "funnel")]),
        });
    }
    for (kind, err) in &input.alarm_errors {
        needs_you.push(NeedsYouItem {
            kind: "alarm_failed",
            count: 1.0,
            text: format!("alarm delivery failed for {kind}: {err}"),
            view: "pipeline",
            query: query(&[("section", "funnel")]),
        });
    }

    Overview {
        memories: None,
        storage: None,
        namespace: input.namespace.clone(),
        last_write_at: newest(input.memory_write_at.clone(), journal_write.last_write_at),
        today: DayCounts {
            arrived: day.observations,
            kept: day.written,
        },
        week_average: DayCounts {
            arrived: week.observations / BASELINE_DAYS,
            kept: week.written / BASELINE_DAYS,
        },
        janitor,
        agents,
        needs_you,
        days: days_of(&entries, input.now_ms, &baseline),
    }
}

pub type GraphViewFn<'a> = dyn Fn(&str) -> Option<GraphView> + Sync + 'a;

pub struct OverviewDeps<'a, S: StorageLike> {
    pub data_dir: &'a Path,
    pub storage: &'a S,
    pub agents: Vec<AgentIdentity>,
    pub usage: TokenUsageMap,
    pub silence_hours: f64,
    pub now: &'a (dyn Fn() -> String + Sync),
    pub graph: Option<&'a GraphViewFn<'a>>,
}

static CONNECTIONS: std::sync::Mutex<BTreeMap<(std::path::PathBuf, String), usize>> =
    std::sync::Mutex::new(BTreeMap::new());

pub fn cache_connections(data_dir: &Path, namespace: &str, count: usize) {
    CONNECTIONS
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .insert((data_dir.to_owned(), namespace.to_owned()), count);
}

fn cached_connections(data_dir: &Path, namespace: &str) -> usize {
    *CONNECTIONS
        .lock()
        .unwrap_or_else(|err| err.into_inner())
        .get(&(data_dir.to_owned(), namespace.to_owned()))
        .unwrap_or(&0)
}

fn count_connections(graph: Option<&GraphViewFn<'_>>, namespace: &str) -> usize {
    let Some(view) = graph.and_then(|view| view(namespace)) else {
        return 0;
    };
    let seen: BTreeSet<String> = view
        .adjacency
        .values()
        .flat_map(|bucket| bucket.iter().map(edge_id))
        .collect();
    seen.len()
}

pub async fn build_overview<S: StorageLike>(
    deps: &OverviewDeps<'_, S>,
    namespace: &str,
) -> Result<Overview, StoreError> {
    let now = (deps.now)();
    let now_ms = ms_of(&now);
    let ingest = crate::overview_stats::ingest(deps.data_dir, namespace).await?;
    let entries = Vec::new();
    let (memories, memory_write_at) =
        crate::overview_stats::memory_summary(deps.storage, deps.data_dir, namespace, now_ms)
            .await?;
    let runs = read_ledger(deps.data_dir, 1, Some(namespace)).await?;
    let alarm_state = read_namespace_alarm_state(deps.data_dir).await;
    let usage = cached_usage(deps.data_dir);
    let ledger = runs.into_iter().next();
    let proposal = match &ledger {
        None => None,
        Some(run) => {
            let id = run.parent_run_id.as_deref().unwrap_or(&run.run_id);
            read_proposal(deps.data_dir, id).await?
        }
    };
    let alarms = cooldowns_for(&alarm_state, namespace);
    let mut res = summarize_overview(&OverviewInput {
        namespace: namespace.to_owned(),
        now_ms,
        entries,
        memory_write_at,
        ledger,
        proposal,
        agents: deps.agents.clone(),
        usage: deps.usage.clone(),
        silence_hours: deps.silence_hours,
        alarms_fired_at: alarms
            .last_fired_at
            .iter()
            .map(|(_, at)| at.clone())
            .collect(),
        alarm_errors: alarms.last_error.clone(),
    });
    let day = crate::overview_stats::ingest_window(
        deps.data_dir,
        namespace,
        &ingest,
        now_ms - DAY_MS,
        now_ms,
    )
    .await?;
    let week = crate::overview_stats::ingest_window(
        deps.data_dir,
        namespace,
        &ingest,
        now_ms - 8.0 * DAY_MS,
        now_ms - DAY_MS,
    )
    .await?;
    res.today = DayCounts {
        arrived: day.arrived as f64,
        kept: day.kept as f64,
    };
    res.week_average = DayCounts {
        arrived: week.arrived as f64 / BASELINE_DAYS,
        kept: week.kept as f64 / BASELINE_DAYS,
    };
    res.days.clear();
    let from = (now_ms / DAY_MS).floor() * DAY_MS - 13.0 * DAY_MS;
    for i in 0..14 {
        let start = from + f64::from(i) * DAY_MS;
        let counts = crate::overview_stats::ingest_window(
            deps.data_dir,
            namespace,
            &ingest,
            start,
            (start + DAY_MS).min(now_ms),
        )
        .await?;
        res.days.push(OverviewDay {
            day: iso_instant(start)
                .unwrap_or_default()
                .chars()
                .take(10)
                .collect(),
            arrived: counts.arrived as f64,
            kept: counts.kept as f64,
        });
    }
    for (kind, count, text, query) in [
        (
            "refused_today",
            day.refused,
            format!("{} refused today", plural(day.refused as f64, "fact")),
            BTreeMap::from([("section".to_owned(), "refused".to_owned())]),
        ),
        (
            "stage_error",
            day.errors,
            format!("{} today", plural(day.errors as f64, "stage error")),
            BTreeMap::from([
                ("section".to_owned(), "journal".to_owned()),
                ("stage".to_owned(), "error".to_owned()),
            ]),
        ),
    ] {
        if count > 0 {
            let at = res
                .needs_you
                .iter()
                .position(|item| item.kind == "alarm_fired" || item.kind == "alarm_failed")
                .unwrap_or(res.needs_you.len());
            res.needs_you.insert(
                at,
                NeedsYouItem {
                    kind,
                    count: count as f64,
                    text,
                    view: "pipeline",
                    query,
                },
            );
        }
    }
    res.last_write_at = newest(res.last_write_at, ingest.last_write);
    res.memories = Some(memories);
    res.storage = usage.map(|usage| StorageView {
        usage,
        connections: if deps.graph.is_some() {
            count_connections(deps.graph, namespace)
        } else {
            cached_connections(deps.data_dir, namespace)
        },
    });
    Ok(res)
}
#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn silent_agent_uses_neutral_identity_for_display_and_filtering() {
        let input = OverviewInput {
            namespace: "main".to_owned(),
            now_ms: ms_of("2026-01-02T00:00:00.000Z"),
            entries: Vec::new(),
            memory_write_at: None,
            ledger: None,
            proposal: None,
            agents: vec![AgentIdentity {
                kind: "local".to_owned(),
                id: "worker-1".to_owned(),
                display_label: Some("Local worker".to_owned()),
            }],
            usage: BTreeMap::from([("worker-1".to_owned(), "2026-01-01T00:00:00.000Z".to_owned())]),
            silence_hours: 12.0,
            alarms_fired_at: Vec::new(),
            alarm_errors: Vec::new(),
        };

        let overview = summarize_overview(&input);
        let agent = &overview.agents[0];
        assert_eq!(agent.agent.kind, "local");
        assert_eq!(agent.agent.id, "worker-1");
        assert_eq!(agent.agent.display_label.as_deref(), Some("Local worker"));
        assert_eq!(agent.state, AgentState::Silent);
        assert_eq!(
            overview.needs_you[0].text,
            "Local worker silent for 24 hours"
        );
        assert_eq!(
            overview.needs_you[0]
                .query
                .get("agentId")
                .map(String::as_str),
            Some("worker-1")
        );
    }
}
