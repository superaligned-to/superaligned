use std::collections::HashMap;
use std::future::Future;
use std::pin::pin;
use std::sync::Arc;
use std::time::Duration;

use tokio::sync::watch;
use tokio::time::{Instant, sleep_until};

use super::create_server::{Msg, Report, Tasks};
use super::server_contract::{Handler, HandlerError, ResolveContext, Signal};
use crate::protocol::{
    AuthGrantType, AuthMetadata, AuthRequiredData, AuthRequiredReason, DecodeOptions, ErrorCode,
    ErrorData, Id, Item, JsonRpcVersion, NegotiatedConnection, NonEmptyString, NonEmptyVec,
    ResolveParams, ResolveResult, RpcEnvelope, RpcErrorResponse, RpcSuccessResponse, encode_frame,
    error_response, item_scope_authorized,
};

pub(crate) fn failure(id: &Id, code: ErrorCode, msg: &str) -> RpcEnvelope {
    RpcEnvelope::Error(error_response(Some(id.clone()), code, msg))
}

pub(crate) fn auth_failure(id: &Id, data: &AuthRequiredData) -> RpcEnvelope {
    let mut res: RpcErrorResponse = error_response(
        Some(id.clone()),
        ErrorCode::AuthRequired,
        "Authentication required",
    );
    res.error.data = Some(ErrorData::AuthRequired(data.clone()));
    RpcEnvelope::Error(res)
}

pub(crate) fn auth_required_data(auth: &AuthMetadata) -> AuthRequiredData {
    match auth {
        AuthMetadata::OAuth2 {
            resource,
            authorization_server,
            scopes,
            grant_types,
        } => AuthRequiredData::OAuth2 {
            reason: AuthRequiredReason::AuthRequired,
            resource: resource.clone(),
            authorization_server: authorization_server.clone(),
            grant_types: grant_types.clone().unwrap_or_else(default_grants),
            scopes: scopes.clone(),
        },
        AuthMetadata::ApiKey { resource, scopes } => AuthRequiredData::ApiKey {
            reason: AuthRequiredReason::AuthRequired,
            resource: resource.clone(),
            scopes: scopes.clone(),
        },
    }
}

fn default_grants() -> NonEmptyVec<AuthGrantType> {
    match NonEmptyVec::new(vec![AuthGrantType::AuthorizationCode]) {
        Ok(v) => v,
        Err(_) => unreachable!("a one-element list is not empty"),
    }
}

#[derive(Debug)]
struct Work {
    model_request_id: Id,
    session_id: Id,
    cancel: watch::Sender<bool>,
}

#[derive(Debug)]
pub(crate) struct Workers {
    work: HashMap<Id, Work>,
    running: usize,
    cap: usize,
}

pub(crate) struct Start {
    pub(crate) id: Id,
    pub(crate) request: ResolveParams,
    pub(crate) connection: Arc<NegotiatedConnection>,
    pub(crate) access_token: Option<Arc<NonEmptyString>>,
    pub(crate) auth: Option<Arc<AuthRequiredData>>,
}

impl Workers {
    pub(crate) fn new(cap: usize) -> Self {
        Self {
            work: HashMap::new(),
            running: 0,
            cap,
        }
    }

    pub(crate) fn start<H: Handler>(
        &mut self,
        rt: &mut Tasks<H>,
        job: Start,
        events: impl Future<Output = ()> + Send + 'static,
    ) -> bool {
        let inflight = job.connection.limits.max_inflight_resolves.get();
        let duplicate = self
            .work
            .values()
            .any(|w| w.model_request_id == job.request.model_request_id);
        if self.work.len() as u64 >= inflight || self.running >= self.cap || duplicate {
            return false;
        }

        let (cancel, rx) = watch::channel(false);
        let deadline = Instant::now() + Duration::from_millis(job.request.timeout_ms.get());
        self.work.insert(
            job.id.clone(),
            Work {
                model_request_id: job.request.model_request_id.clone(),
                session_id: job.request.session_id.clone(),
                cancel,
            },
        );
        self.running += 1;

        let report = rt.report(Msg::Finished {
            id: job.id.clone(),
            response: failure(&job.id, ErrorCode::InternalError, "Handler failed"),
        });
        let ctx = ResolveContext {
            connection: job.connection,
            request: Arc::new(job.request),
            signal: Signal::new(rx),
            deadline,
            access_token: job.access_token,
        };
        rt.set.spawn(run(
            Arc::clone(&rt.handler),
            ctx,
            events,
            job.auth,
            job.id,
            report,
        ));
        true
    }

    pub(crate) fn stop(&mut self, id: &Id, code: ErrorCode) -> Option<RpcEnvelope> {
        let work = self.work.remove(id)?;
        work.cancel.send_replace(true);
        Some(failure(id, code, "Resolve stopped"))
    }

    pub(crate) fn finished(&mut self, id: &Id, response: RpcEnvelope) -> Option<RpcEnvelope> {
        self.running = self.running.saturating_sub(1);
        self.work.remove(id).map(|_| response)
    }

    pub(crate) fn end_session(&mut self, session: &Id) -> Vec<RpcEnvelope> {
        let ids: Vec<Id> = self
            .work
            .iter()
            .filter(|(_, w)| w.session_id == *session)
            .map(|(id, _)| id.clone())
            .collect();
        ids.iter()
            .filter_map(|id| self.stop(id, ErrorCode::ScopeDenied))
            .collect()
    }

    pub(crate) fn close(&mut self) {
        for work in self.work.values() {
            work.cancel.send_replace(true);
        }
        self.work.clear();
    }
}

async fn run<H: Handler>(
    handler: Arc<H>,
    ctx: ResolveContext,
    events: impl Future<Output = ()>,
    auth: Option<Arc<AuthRequiredData>>,
    id: Id,
    mut report: Report,
) {
    let deadline = ctx.deadline;
    let request = Arc::clone(&ctx.request);
    let signal = ctx.signal.clone();
    let max_frame =
        usize::try_from(ctx.connection.limits.max_frame_bytes.get()).unwrap_or(usize::MAX);
    let expired = |id: &Id| Msg::Finished {
        id: id.clone(),
        response: failure(id, ErrorCode::DeadlineExceeded, "Resolve stopped"),
    };

    tokio::select! {
        () = events => {}
        () = signal.cancelled() => return,
        () = sleep_until(deadline) => {
            report.set(expired(&id));
            return;
        }
    }
    if signal.is_cancelled() {
        return;
    }
    if Instant::now() >= deadline {
        report.set(expired(&id));
        return;
    }

    let mut fut = pin!(handler.resolve(ctx));
    let res = tokio::select! {
        r = &mut fut => r,
        () = sleep_until(deadline) => {
            report.notify(Msg::Expired(id.clone()));
            fut.await
        }
    };
    if Instant::now() >= deadline {
        report.set(expired(&id));
        return;
    }

    let response = complete(res, &request, &id, auth.as_deref(), max_frame);
    report.set(Msg::Finished { id, response });
}

fn complete(
    res: Result<Vec<Item>, HandlerError>,
    req: &ResolveParams,
    id: &Id,
    auth: Option<&AuthRequiredData>,
    max_frame: usize,
) -> RpcEnvelope {
    let items = match (res, auth) {
        (Ok(items), _) => items,
        (Err(HandlerError::AuthRequired), Some(data)) => return auth_failure(id, data),
        (Err(HandlerError::AuthRequired), None) => {
            return failure(id, ErrorCode::Unsupported, "Request failed");
        }
        (Err(HandlerError::Failed), _) => {
            return failure(id, ErrorCode::InternalError, "Handler failed");
        }
    };

    let limit = || failure(id, ErrorCode::ResourceExhausted, "Response limit");
    let bytes = serde_json::to_vec(&items).map_or(u64::MAX, |b| b.len() as u64);
    if items.len() as u64 > req.budget.max_items.get() || bytes > req.budget.max_bytes.get() {
        return limit();
    }
    if items.iter().any(|i| !item_scope_authorized(&i.scope, req)) {
        return failure(id, ErrorCode::ScopeDenied, "Item scope denied");
    }

    let Ok(result) = serde_json::to_value(ResolveResult { items }) else {
        return failure(id, ErrorCode::InternalError, "Handler failed");
    };
    let response = RpcEnvelope::Success(RpcSuccessResponse {
        jsonrpc: JsonRpcVersion::V2,
        id: id.clone(),
        result,
    });
    let opts = DecodeOptions {
        max_frame_bytes: max_frame,
        ..DecodeOptions::default()
    };
    if encode_frame(&response, opts).is_err() {
        return limit();
    }
    response
}
