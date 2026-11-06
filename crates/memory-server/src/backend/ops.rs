use memory_core::js_json::JsonValue;
use memory_service::activity::{ActivityRequest, UnlinkedInput};
use memory_service::service::{
    ConfirmRequest, Diagnosis, IngestJournalIn, MaintainRequest, PurgeRequest, RecallJournalIn,
    StartImport,
};
use memory_store::port::StorageLike;

use super::agent::recall_in;
use super::agent_conv::{bflag, bnum, braw, bstr, json_of, list_response, n, obj, qstr, s, strs};
use super::{ServiceBackend, fail_of};
use crate::seam::{Call, Fail, Out};

fn q_num(c: &Call<'_>, k: &str) -> Option<f64> {
    c.url
        .get(k)
        .map(|v| JsonValue::String(v.to_owned()).to_number())
}

fn q_or_null(c: &Call<'_>, k: &str) -> JsonValue {
    c.url.get(k).map_or(JsonValue::Null, s)
}

fn undo_json(o: &memory_service::correction_apply::CorrectionUndoOutcome) -> JsonValue {
    let mut out = vec![
        ("undone", JsonValue::Bool(o.undone)),
        ("noop", JsonValue::Bool(o.noop)),
    ];
    if let Some(r) = &o.reason {
        out.push(("reason", s(r)));
    }
    if let Some(r) = &o.namespace {
        out.push(("namespace", s(r)));
    }
    if let Some(r) = &o.superseded_id {
        out.push(("supersededId", s(r)));
    }
    if let Some(r) = &o.successor_id {
        out.push(("successorId", s(r)));
    }
    if let Some(r) = &o.restored {
        out.push(("restored", json_of(r)));
    }
    if o.ledger_dropped {
        out.push(("ledgerDropped", JsonValue::Bool(true)));
    }
    obj(out)
}

fn run_id_of(body: &JsonValue) -> String {
    match body.get("runId") {
        None | Some(JsonValue::Null) => String::new(),
        Some(v) => v.to_display_string(),
    }
}

pub(super) async fn handle<S: StorageLike + 'static>(
    b: &ServiceBackend<S>,
    c: &Call<'_>,
) -> Option<Result<Out, Fail>> {
    let svc = &*b.svc;
    let p = c.access;
    let body = c.body;
    let url = c.url;
    let null = JsonValue::Null;
    let out: Result<Out, Fail> = match c.key {
        "GET /v1/ingest-health" => svc
            .ingest_health(p, url.get("namespace"), q_num(c, "windowHours"))
            .await
            .map(Out::Json)
            .map_err(|f| fail_of(&f)),
        "GET /v1/overview" => svc
            .overview(p)
            .await
            .map(Out::Json)
            .map_err(|f| fail_of(&f)),
        "GET /v1/ingest-journal" => {
            let req = IngestJournalIn {
                namespace: qstr(url, "namespace"),
                cursor: qstr(url, "cursor"),
                stage: qstr(url, "stage"),
                reason: qstr(url, "reason"),
                session: qstr(url, "session"),
                token_id: None,
                since: qstr(url, "since"),
                until: qstr(url, "until"),
                limit: q_num(c, "limit"),
            };
            svc.ingest_journal(p, &req)
                .await
                .map(Out::Json)
                .map_err(|f| fail_of(&f))
        }
        "POST /v1/ingest-journal/keep" => svc
            .keep_refused(p, body)
            .await
            .map(Out::Json)
            .map_err(|f| fail_of(&f)),
        "GET /v1/recall-journal" => {
            let req = RecallJournalIn {
                namespace: qstr(url, "namespace"),
                token_id: None,
                since: qstr(url, "since"),
                until: qstr(url, "until"),
                cursor: qstr(url, "cursor"),
                limit: q_num(c, "limit"),
            };
            svc.recall_journal(p, &req)
                .await
                .map(Out::Json)
                .map_err(|f| fail_of(&f))
        }
        "GET /v1/activity" => {
            let req = ActivityRequest {
                namespace: qstr(url, "namespace"),
                since: qstr(url, "since"),
                until: qstr(url, "until"),
                kind: qstr(url, "kind"),
                unlinked: qstr(url, "unlinked").map(UnlinkedInput::Text),
                token_id: None,
                session: qstr(url, "session"),
                cursor: qstr(url, "cursor"),
                session_cursor: qstr(url, "sessionCursor"),
                limit: q_num(c, "limit"),
            };
            svc.activity(p, &req)
                .await
                .map(Out::Json)
                .map_err(|f| fail_of(&f))
        }
        "GET /v1/traffic" => svc
            .traffic(p, url.get("namespace"), url.get("window"))
            .await
            .map(Out::Json)
            .map_err(|f| fail_of(&f)),
        "POST /v1/diagnose" => {
            async {
                let req = recall_in(body);
                let diag = svc
                    .diagnose_recall(p, body.get("mode"), &req)
                    .await
                    .map_err(|f| fail_of(&f))?;
                let combos = body.get("combinations").unwrap_or(&null);
                let json = match diag {
                    Diagnosis::Explain(v) => v,
                    Diagnosis::Delegated {
                        mode: "probe",
                        diagnostic,
                    } => svc
                        .start_probe(&diagnostic, combos)
                        .await
                        .map_err(|f| fail_of(&f))?,
                    Diagnosis::Delegated { diagnostic, .. } => {
                        let prompt = bstr(body, "prompt").unwrap_or_default();
                        svc.diagnose_sweep(&diagnostic, &prompt, combos)
                            .await
                            .map_err(|f| fail_of(&f))?
                    }
                };
                Ok(Out::Json(json))
            }
            .await
        }
        "GET /v1/diagnose" => svc
            .probe_status(p, &q_or_null(c, "jobId"))
            .await
            .map(Out::Json)
            .map_err(|f| fail_of(&f)),
        "POST /v1/import" => {
            async {
                let req = StartImport {
                    body: body.clone(),
                    agent: c.agent.cloned(),
                };
                let id = svc.start_import(p, &req).await.map_err(|f| fail_of(&f))?;
                Ok(Out::Json(obj(vec![("jobId", s(&id))])))
            }
            .await
        }
        "GET /v1/import" => svc
            .import_status(p, &q_or_null(c, "jobId"))
            .await
            .map(|job| Out::Json(json_of(&job)))
            .map_err(|f| fail_of(&f)),
        "GET /v1/documents" => match svc.list_documents(p, &q_or_null(c, "namespace")).await {
            Err(f) => Err(fail_of(&f)),
            Ok(docs) => list_response(
                c,
                &docs,
                |d| format!("{}:{}", d.imported_at, d.slug),
                true,
                |page| JsonValue::Array(page.iter().map(json_of).collect()),
                Some("documents"),
            ),
        },
        "GET /v1/import-sources" => svc
            .import_sources(p)
            .map(|kinds| {
                Out::Json(obj(vec![(
                    "kinds",
                    JsonValue::Array(kinds.iter().map(|k| s(k)).collect()),
                )]))
            })
            .map_err(|f| fail_of(&f)),
        "POST /v1/maintain" => svc
            .maintain(
                p,
                &MaintainRequest {
                    apply: bflag(body, "apply"),
                    trigger: bstr(body, "trigger"),
                },
            )
            .await
            .map(Out::Json)
            .map_err(|f| fail_of(&f)),
        "POST /v1/restore" => svc
            .restore(p, &run_id_of(body))
            .await
            .map(Out::Json)
            .map_err(|f| fail_of(&f)),
        "GET /v1/janitor/runs" => match svc
            .list_janitor_runs(p, url.get("namespace"), None, true)
            .await
        {
            Err(f) => Err(fail_of(&f)),
            Ok(runs) => list_response(
                c,
                &runs,
                |r| format!("{}:{}", r.at, r.run_id),
                true,
                |page| JsonValue::Array(page.iter().map(json_of).collect()),
                None,
            ),
        },
        "GET /v1/janitor/run" => svc
            .get_janitor_run(p, &q_or_null(c, "runId"))
            .await
            .map(|view| {
                let mut out = vec![("entry", json_of(&view.entry))];
                if let Some(proposal) = &view.proposal {
                    out.push(("proposal", proposal.to_json()));
                }
                Out::Json(obj(out))
            })
            .map_err(|f| fail_of(&f)),
        "POST /v1/janitor/apply" => svc
            .apply_janitor_actions(
                p,
                body.get("runId").unwrap_or(&null),
                body.get("actionIds").unwrap_or(&null),
            )
            .await
            .map(|res| {
                Out::Json(obj(vec![
                    ("childRunId", s(&res.child_run_id)),
                    ("applied", strs(&res.applied)),
                    (
                        "skipped",
                        JsonValue::Array(
                            res.skipped
                                .iter()
                                .map(|k| obj(vec![("id", s(&k.id)), ("reason", s(k.reason))]))
                                .collect(),
                        ),
                    ),
                    ("remaining", n(res.remaining as f64)),
                ]))
            })
            .map_err(|f| fail_of(&f)),
        "POST /v1/confirm" => svc
            .confirm(
                p,
                &ConfirmRequest {
                    ids: braw(body, "ids").unwrap_or(JsonValue::Null),
                },
            )
            .await
            .map(|count| Out::Json(obj(vec![("confirmed", n(count as f64))])))
            .map_err(|f| fail_of(&f)),
        "POST /v1/purge" => svc
            .purge(
                p,
                &PurgeRequest {
                    window_days: bnum(body, "windowDays"),
                    apply: bflag(body, "apply"),
                },
            )
            .await
            .map(|report| Out::Json(json_of(&report)))
            .map_err(|f| fail_of(&f)),
        "POST /v1/corrections/undo" => svc
            .undo_correction(p, body.get("id").unwrap_or(&null))
            .await
            .map(|o| Out::Json(undo_json(&o)))
            .map_err(|f| fail_of(&f)),
        _ => return None,
    };
    Some(out)
}
