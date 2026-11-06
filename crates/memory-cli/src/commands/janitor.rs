use std::path::Path;

use inquire::validator::Validation;
use inquire::{Confirm, MultiSelect, Select, Text};
use memory_core::js_json::JsonValue;
use memory_service::config::Config;
use memory_service::janitor::ledger::read_ledger;
use memory_service::settings::{SettingsStore, StoreEntries, effective_get, open_settings};

use super::store_write::{now_iso, obj, str_val};
use crate::args::has;
use crate::prompt::{PromptCancelled, can_prompt, cancelled, current_io, missing_flags};
use crate::result::CommandResult;

const CATEGORIES: [&str; 10] = [
    "fact",
    "decision",
    "preference",
    "commitment",
    "relationship",
    "principle",
    "moment",
    "skill",
    "procedure",
    "correction",
];

const POSTURES: [&str; 3] = ["propose", "apply", "off"];

#[derive(Clone, Debug, PartialEq)]
pub struct JanitorSettings {
    pub proposal_only: bool,
    pub archive_days: f64,
    pub protected: Vec<String>,
    pub mode: String,
    pub max_calls: f64,
    pub max_usd: f64,
}

pub fn settings_from(eff: &StoreEntries) -> JanitorSettings {
    let num = |k: &str| effective_get(eff, k).map_or(0.0, JsonValue::to_number);
    JanitorSettings {
        proposal_only: effective_get(eff, "janitorMode").and_then(JsonValue::as_str)
            == Some("propose"),
        archive_days: num("retentionArchiveDays"),
        protected: match effective_get(eff, "retentionProtectedCategories") {
            Some(JsonValue::Array(a)) => a
                .iter()
                .filter_map(|v| v.as_str().map(str::to_owned))
                .collect(),
            _ => Vec::new(),
        },
        mode: effective_get(eff, "janitorMode")
            .and_then(JsonValue::as_str)
            .unwrap_or("auto")
            .to_owned(),
        max_calls: effective_get(eff, "janitorBudget")
            .and_then(|v| v.get("maxLlmCalls"))
            .and_then(JsonValue::as_f64)
            .unwrap_or(25.0),
        max_usd: effective_get(eff, "janitorBudget")
            .and_then(|v| v.get("maxUsd"))
            .and_then(JsonValue::as_f64)
            .unwrap_or(1.0),
    }
}

fn js_num(n: f64) -> String {
    JsonValue::Number(n).to_display_string()
}

pub fn describe(s: &JanitorSettings) -> Vec<String> {
    let posture = if s.mode == "off" {
        "off; pending jobs stay queued"
    } else if s.proposal_only {
        "proposes only \u{2014} it changes nothing"
    } else {
        "applies its decisions on its own"
    };
    let decay = if s.archive_days == 0.0 {
        "never archives for disuse".to_owned()
    } else {
        format!(
            "archives anything unread for {} days",
            js_num(s.archive_days)
        )
    };
    let prot = if s.protected.is_empty() {
        "nothing is protected by category".to_owned()
    } else {
        format!("never touches {}", s.protected.join(", "))
    };
    vec![
        format!("Posture      {posture}"),
        format!("Disuse       {decay}"),
        format!("Protected    {prot}"),
        format!("Mode         {}", s.mode),
        format!(
            "Budget       {} model calls, ${:.2} per run",
            s.max_calls, s.max_usd
        ),
    ]
}

fn with_posture(cur: &JanitorSettings, posture: &str) -> JanitorSettings {
    let mut n = cur.clone();
    n.mode = if posture == "apply" { "auto" } else { posture }.to_owned();
    if posture == "off" {
        n.proposal_only = true;
    } else {
        n.proposal_only = posture == "propose";
    }
    n
}

fn flag_val(argv: &[String], flag: &str) -> Option<String> {
    if let Some(i) = argv.iter().position(|a| a == flag) {
        return argv.get(i + 1).cloned();
    }
    let pre = format!("{flag}=");
    argv.iter()
        .find_map(|a| a.strip_prefix(&pre).map(str::to_owned))
}

fn patch_of(s: &JanitorSettings) -> JsonValue {
    obj(vec![
        ("janitorMode", str_val(&s.mode)),
        ("retentionArchiveDays", JsonValue::Number(s.archive_days)),
        (
            "retentionProtectedCategories",
            JsonValue::Array(s.protected.iter().map(|c| str_val(c)).collect()),
        ),
        (
            "janitorBudget",
            obj(vec![
                ("maxLlmCalls", JsonValue::Number(s.max_calls)),
                ("maxUsd", JsonValue::Number(s.max_usd)),
            ]),
        ),
    ])
}

fn note(body: &[String], title: &str) {
    println!("{title}");
    for l in body {
        println!("  {l}");
    }
}

fn range_check(
    lo: f64,
    hi: f64,
    msg: &'static str,
) -> impl Fn(&str) -> Result<Validation, inquire::CustomUserError> + Clone {
    move |v: &str| {
        let n = JsonValue::String(v.to_owned()).to_number();
        if !n.is_finite() || n < lo || n > hi {
            return Ok(Validation::Invalid(msg.into()));
        }
        Ok(Validation::Valid)
    }
}

async fn interactive(
    cur: &JanitorSettings,
    store: &mut SettingsStore,
) -> Result<(), PromptCancelled> {
    println!("memory janitor");
    note(&describe(cur), "How it is set up now");
    let chosen = cancelled(
        Select::new(
            "What should a run do?",
            vec!["Propose only", "Apply on its own", "Turn it off"],
        )
        .with_starting_cursor(usize::from(!cur.proposal_only))
        .prompt(),
    )?;
    let at = now_iso();
    if chosen == "Turn it off" {
        let sure = cancelled(
            Confirm::new("Turn the janitor off entirely? Nothing will be curated.")
                .with_default(false)
                .prompt(),
        )?;
        if !sure {
            println!("Left it as it was.");
            return Ok(());
        }
        let _ = store
            .write(&patch_of(&with_posture(cur, "off")), "cli", &at)
            .await;
        println!("The janitor is off. Pending jobs stay queued.");
        return Ok(());
    }
    let days = cancelled(
        Text::new("Archive a record after how many days without a read?")
            .with_initial_value(&js_num(cur.archive_days))
            .with_validator(range_check(0.0, 36500.0, "A number of days, 0 to 36500."))
            .prompt(),
    )?;
    let defaults: Vec<usize> = CATEGORIES
        .iter()
        .enumerate()
        .filter(|(_, c)| cur.protected.iter().any(|p| p == *c))
        .map(|(i, _)| i)
        .collect();
    let prot = cancelled(
        MultiSelect::new(
            "Which categories should it never archive?",
            CATEGORIES.to_vec(),
        )
        .with_default(&defaults)
        .prompt(),
    )?;
    let next = JanitorSettings {
        proposal_only: chosen == "Propose only",
        archive_days: JsonValue::String(days).to_number(),
        protected: prot.iter().map(|c| (*c).to_owned()).collect(),
        mode: if chosen == "Propose only" {
            "propose"
        } else {
            "auto"
        }
        .to_owned(),
        max_calls: cur.max_calls,
        max_usd: cur.max_usd,
    };
    note(&describe(&next), "How it will be set up");
    if cur.proposal_only && !next.proposal_only {
        note(
            &[
                "An applying run archives, merges and writes on its own.".to_owned(),
                "Everything it does is reversible with `memory restore <runId>`,".to_owned(),
                "and nothing it does removes a record from disk.".to_owned(),
            ],
            "Before you turn this on",
        );
    }
    let save = cancelled(
        Confirm::new("Save this? It takes effect on the next run.")
            .with_default(true)
            .prompt(),
    )?;
    if !save {
        println!("Left it as it was.");
        return Ok(());
    }
    let _ = store.write(&patch_of(&next), "cli", &at).await;
    println!(
        "{}",
        if next.proposal_only {
            "Saved. Read a few runs with `memory janitor --status` before letting it apply."
        } else {
            "Saved. The next run will act."
        }
    );
    Ok(())
}

pub async fn run_janitor(cfg: &Config, argv: &[String]) -> CommandResult {
    let mut store = match open_settings(cfg).await {
        Ok(s) => s,
        Err(e) => return CommandResult::fail(vec![e.text().to_owned()]),
    };
    let cur = settings_from(store.read());
    if has(argv, "--status") || has(argv, "status") {
        let ledger = read_ledger(Path::new(&cfg.data_dir), 5, None)
            .await
            .unwrap_or_default();
        let runs: Vec<String> = if ledger.is_empty() {
            vec!["No run has been recorded yet.".to_owned()]
        } else {
            ledger
                .iter()
                .map(|e| {
                    format!(
                        "  {}  {}  {} archived, {} merged, {} concluded",
                        e.at,
                        if e.applied { "applied" } else { "proposed" },
                        e.governance_actions,
                        e.entity_merges,
                        e.derivations
                    )
                })
                .collect()
        };
        let mut out = describe(&cur);
        out.push(String::new());
        out.push("Recent runs:".to_owned());
        out.extend(runs);
        return CommandResult::ok(out);
    }
    if let Some(posture) = flag_val(argv, "--posture") {
        if !POSTURES.contains(&posture.as_str()) {
            return CommandResult::fail(vec![format!(
                "--posture takes propose, apply or off, not {posture}"
            )]);
        }
        let next = with_posture(&cur, &posture);
        return match store.write(&patch_of(&next), "cli", &now_iso()).await {
            Ok(_) => CommandResult::ok(describe(&next)),
            Err(e) => CommandResult::fail(vec![e.text().to_owned()]),
        };
    }
    if !can_prompt(&current_io()) {
        return CommandResult::fail(missing_flags(
            "memory janitor",
            &["--status", "--posture propose|apply|off"],
        ));
    }
    match interactive(&cur, &mut store).await {
        Ok(()) => CommandResult::ok(Vec::new()),
        Err(_) => CommandResult {
            exit_code: 1,
            out: Vec::new(),
            err: Vec::new(),
            linger: false,
        },
    }
}
