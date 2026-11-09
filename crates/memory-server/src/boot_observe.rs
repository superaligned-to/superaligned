use std::path::Path;

use memory_core::digest::ingest_summary::{
    JournalEntry as SummaryEntry, SummaryInput, summarize_ingest, window_bounds,
};
use memory_core::js_json::JsonValue;
use memory_service::admin::eff::Eff;
use memory_service::alarm::{
    AlarmDecisionInput, AlarmThresholds, cooldowns_for, deliver_alarm, evaluate_alarm,
    read_namespace_alarm_state, record_observation,
};
use memory_service::config::Config;
use memory_service::correction_ledger::{CorrectionRetention, sweep_corrections};
use memory_service::ingest_queue::{read_dropped_appends, read_journal_since, sweep_journals};
use memory_service::recall_feedback::{RecallFeedbackRetention, sweep_recall_feedback};
use memory_service::recall_journal::{RecallSweepPolicy, sweep_recall_journals};
use memory_service::rule_proposals::{RuleProposalRetention, sweep_rule_proposals};
use memory_service::settings::{StoreEntries, read_store_async};
use memory_service::telegram::{TelegramConfig, is_telegram_configured};
use memory_store::backup::{BackupSink, SharedSink};

use crate::boot::Edition;
use crate::log;

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_millis() as f64)
}

pub async fn sweep_all(
    entries: &StoreEntries,
    namespaces: Vec<String>,
    at: f64,
    sink: Option<&dyn BackupSink>,
) {
    let e = Eff(entries);
    let dir = Path::new(e.str("data_dir").unwrap_or_default());
    let retention = e.num("journal_retention_days");
    let max_age = e.num("journal_max_age_days");
    let recall = e
        .get("recall_journal_retention_days")
        .and_then(JsonValue::as_f64);
    let audit = e
        .get("audit_retention_days")
        .and_then(JsonValue::as_f64)
        .map(|d| d.max(0.0) as u32);
    let _ = sweep_journals(
        dir,
        &namespaces,
        retention.max(0.0) as u32,
        max_age.max(0.0) as u32,
        at,
        audit,
        sink,
    )
    .await;
    let _ = sweep_recall_journals(
        dir,
        &RecallSweepPolicy {
            journal_retention_days: retention,
            recall_journal_retention_days: recall,
            namespaces,
        },
        at,
    )
    .await;
    let _ = sweep_recall_feedback(
        dir,
        RecallFeedbackRetention {
            recall_journal_retention_days: recall,
        },
        at,
    )
    .await;
    let _ = sweep_corrections(
        dir,
        CorrectionRetention {
            journal_retention_days: retention,
            journal_max_age_days: max_age,
        },
        at,
    )
    .await;
    let _ = sweep_rule_proposals(
        dir,
        RuleProposalRetention {
            journal_retention_days: retention,
            journal_max_age_days: max_age,
        },
        at,
    )
    .await;
}

fn telegram_of(e: &Eff<'_>, dir: &str) -> TelegramConfig {
    TelegramConfig {
        data_dir: dir.into(),
        telegram_bot_token: e.str("telegram_bot_token").map(str::to_owned),
        telegram_chat_id: e.str("telegram_chat_id").map(str::to_owned),
        telegram_thread_id: e.get("telegram_thread_id").and_then(JsonValue::as_f64),
    }
}

async fn evaluate(e: &Eff<'_>, tg: &TelegramConfig, namespace: &str, at: f64) {
    let dir = Path::new(e.str("data_dir").unwrap_or_default());
    let (hours, days) = (e.num("alarm_window_hours"), e.num("alarm_baseline_days"));
    let bounds = window_bounds(at, hours, days);
    let state = read_namespace_alarm_state(dir).await;
    let since = at - hours * 3_600_000.0 - days * 86_400_000.0;
    let entries = read_journal_since(dir, namespace, since)
        .await
        .unwrap_or_default();
    let dropped = read_dropped_appends(dir, namespace).await.unwrap_or(0.0);
    let newest = entries
        .iter()
        .filter(|x| x.stage == "observed")
        .map(|x| x.at.clone())
        .max();
    if let Some(at_iso) = &newest {
        record_observation(dir, namespace, at_iso).await;
    }
    let summary_entries: Vec<SummaryEntry> = entries
        .iter()
        .map(|x| SummaryEntry {
            at: x.at.clone(),
            stage: x.stage.clone(),
            verdict: x.verdict.clone(),
            facts: x.facts.map(|f| f as f64),
            error: x.error.clone().map(JsonValue::String),
        })
        .collect();
    let summary = summarize_ingest(&SummaryInput {
        entries: summary_entries,
        window: bounds.window.clone(),
        baseline: bounds.baseline,
        dropped_appends: dropped,
    });
    let cooldowns = cooldowns_for(&state, namespace);
    let ever = newest.is_some()
        || state
            .last_observed_at
            .iter()
            .any(|(name, _)| name == namespace);
    let decision = evaluate_alarm(&AlarmDecisionInput {
        summary: &summary,
        thresholds: AlarmThresholds {
            window_hours: e.num("alarm_window_hours"),
            cooldown_hours: e.num("alarm_cooldown_hours"),
            duplicate_share: e.num("alarm_duplicate_share"),
        },
        last_fired_at: &cooldowns,
        at: bounds.window.to.clone(),
        namespace: Some(namespace.to_owned()),
        ever_observed: ever,
    });
    let Some(alarm) = decision.alarm else { return };
    let Ok(http) = memory_service::llm::openai::http_client() else {
        return;
    };
    let delivered = deliver_alarm(&http, tg, &alarm, e.num("alarm_cooldown_hours")).await;
    if !delivered {
        log::warn(
            "alarm delivery failed",
            &[
                ("kind", JsonValue::String(alarm.kind.clone())),
                ("namespace", JsonValue::String(namespace.to_owned())),
            ],
        );
    }
}

/// `scheduled`: a backup scheduler runs beside this server, so a missing
/// backup is news. Without one (container mode) nobody would produce it.
pub async fn pass<E: Edition>(cfg: &Config, edition: &E, scheduled: bool) {
    let at = now_ms();
    let Ok(store) = read_store_async(&cfg.data_dir).await else {
        return;
    };
    let entries = edition.resolve_settings(cfg, &store);
    let sink = match memory_service::backup::open_sink(cfg) {
        Ok(s) => {
            sweep_all(
                &entries,
                edition.swept_namespaces(&entries),
                at,
                s.as_deref(),
            )
            .await;
            s
        }
        Err(e) => {
            log::warn(
                "journal sweep skipped: the backup sink is unusable",
                &[("error", JsonValue::String(e))],
            );
            None
        }
    };
    let e = Eff(&entries);
    let tg = telegram_of(&e, &cfg.data_dir);
    if !is_telegram_configured(&tg) {
        return;
    }
    if scheduled && let Some(sink) = &sink {
        backup_alarm(&e, &tg, sink, at).await;
    }
    for namespace in edition.namespaces(&entries) {
        evaluate(&e, &tg, &namespace, at).await;
    }
}

async fn backup_alarm(e: &Eff<'_>, tg: &TelegramConfig, sink: &SharedSink, at: f64) {
    let last = memory_service::backup::last_backup_ms(sink, at).await;
    if !memory_service::backup::stale(last, at) {
        return;
    }
    let Some(iso) = memory_core::iso_instant(at) else {
        return;
    };
    let alarm = memory_service::backup::stale_alarm(&iso, last, at);
    let Ok(http) = memory_service::llm::openai::http_client() else {
        return;
    };
    if !deliver_alarm(&http, tg, &alarm, e.num("alarm_cooldown_hours")).await {
        log::warn(
            "alarm delivery failed",
            &[("kind", JsonValue::String(alarm.kind.clone()))],
        );
    }
}
