use std::path::Path;

use bfm_core::js_json::JsonValue;
use bfm_service::admin::eff::Eff;
use bfm_service::config::Config;
use bfm_service::correction_ledger::{CorrectionRetention, sweep_corrections};
use bfm_service::ingest_log_sweep::sweep_logs;
use bfm_service::recall_feedback::{RecallFeedbackRetention, sweep_recall_feedback};
use bfm_service::recall_log::{RecallSweepPolicy, sweep_recall_logs};
use bfm_service::settings::{StoreEntries, read_store_async};
use bfm_store::backup::{BackupSink, SharedSink};

use crate::boot::Edition;
use bfm_core::log;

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
    let retention = e.num("ingest_log_retention_days");
    let max_age = e.num("ingest_log_max_age_days");
    let recall = e
        .get("recall_log_retention_days")
        .and_then(JsonValue::as_f64);
    let audit = e
        .get("audit_retention_days")
        .and_then(JsonValue::as_f64)
        .map(|d| d.max(0.0) as u32);
    let _ = sweep_logs(
        dir,
        &namespaces,
        retention.max(0.0) as u32,
        max_age.max(0.0) as u32,
        at,
        audit,
        sink,
    )
    .await;
    let _ = sweep_recall_logs(
        dir,
        &RecallSweepPolicy {
            ingest_log_retention_days: retention,
            recall_log_retention_days: recall,
            namespaces,
        },
        at,
    )
    .await;
    let _ = sweep_recall_feedback(
        dir,
        RecallFeedbackRetention {
            recall_log_retention_days: recall,
        },
        at,
    )
    .await;
    let _ = sweep_corrections(
        dir,
        CorrectionRetention {
            ingest_log_retention_days: retention,
            ingest_log_max_age_days: max_age,
        },
        at,
    )
    .await;
}

/// `scheduled`: a backup scheduler runs beside this server, so a missing
/// backup is news. Without one (container mode) nobody would produce it.
pub async fn pass<E: Edition>(cfg: &Config, edition: &E, scheduled: bool) {
    let at = now_ms();
    let Ok(store) = read_store_async(&cfg.data_dir).await else {
        return;
    };
    let entries = edition.resolve_settings(cfg, &store);
    let sink = match bfm_service::backup::open_sink(cfg) {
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
                "server",
                "queue sweep skipped: the backup sink is unusable",
                &[("error", JsonValue::String(e))],
            );
            None
        }
    };
    if scheduled && let Some(sink) = &sink {
        warn_stale_backup(sink, at).await;
    }
}

async fn warn_stale_backup(sink: &SharedSink, at: f64) {
    let last = bfm_service::backup::last_backup_ms(sink, at).await;
    if bfm_service::backup::stale(last, at) {
        log::warn("server", "no recent backup", &[]);
    }
}
