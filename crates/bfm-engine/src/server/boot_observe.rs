use std::path::Path;

use crate::service::admin::eff::Eff;
use crate::service::audit::AUDIT_RETENTION_DAYS;
use crate::service::config::Config;
use crate::service::config::Entries;
use crate::service::correction::ledger::{CorrectionRetention, sweep_corrections};
use crate::service::ingest_log::sweep::sweep_logs;
use crate::service::recall::feedback::{RecallFeedbackRetention, sweep_recall_feedback};
use crate::service::recall::log::{RecallSweepPolicy, sweep_recall_logs};
use crate::store::backup::{BackupSink, SharedSink};
use serde_json::Value;

use crate::core::log;

fn now_ms() -> f64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map_or(0.0, |d| d.as_millis() as f64)
}

pub(crate) async fn sweep_all(
    entries: &Entries,
    namespaces: Vec<String>,
    at: f64,
    sink: Option<&dyn BackupSink>,
) {
    let e = Eff(entries);
    let dir = Path::new(e.str("data_dir").unwrap_or_default());
    let retention = e.num("ingest_log_retention_days");
    let max_age = e.num("ingest_log_max_age_days");
    let recall = Some(crate::service::recall::log::RECALL_LOG_RETENTION_DAYS);
    let audit = Some(AUDIT_RETENTION_DAYS);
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
pub(crate) async fn pass(cfg: &Config, scheduled: bool) {
    let at = now_ms();
    let entries = crate::service::config::effective(cfg);
    let sink = match crate::service::backup::open_sink(cfg) {
        Ok(s) => {
            sweep_all(
                &entries,
                vec![crate::core::namespaces::NAMESPACE.to_owned()],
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
                &[("error", Value::String(e))],
            );
            None
        }
    };
    if scheduled && let Some(sink) = &sink {
        warn_stale_backup(sink, at).await;
    }
}

async fn warn_stale_backup(sink: &SharedSink, at: f64) {
    let last = crate::service::backup::last_backup_ms(sink, at).await;
    if crate::service::backup::stale(last, at) {
        log::warn("server", "no recent backup", &[]);
    }
}
