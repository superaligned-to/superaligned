use serde::Deserialize;
use serde::de::DeserializeOwned;
use serde_json::Value;

use super::change::ChangeParams;
use super::event::EventParams;
use super::initialize::InitializeParams;
use super::primitives::Id;
use super::receipt::ReceiptParams;
use super::resolve::ResolveParams;
use super::rpc_envelope::{ErrorCode, RpcEnvelope};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum Method {
    Initialize,
    Resolve,
    EventsNotify,
    ContextChanged,
    Receipt,
}

impl Method {
    pub const ALL: [Self; 5] = [
        Self::Initialize,
        Self::Resolve,
        Self::EventsNotify,
        Self::ContextChanged,
        Self::Receipt,
    ];

    pub fn as_str(self) -> &'static str {
        match self {
            Self::Initialize => "initialize",
            Self::Resolve => "context/resolve",
            Self::EventsNotify => "events/notify",
            Self::ContextChanged => "context/changed",
            Self::Receipt => "context/receipt",
        }
    }

    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|m| m.as_str() == name)
    }

    pub fn is_request(self) -> bool {
        matches!(self, Self::Initialize | Self::Resolve)
    }
}

#[derive(Debug, Clone, PartialEq)]
pub enum KnownMessage {
    Initialize(InitializeParams),
    Resolve(ResolveParams),
    EventsNotify(EventParams),
    ContextChanged(ChangeParams),
    Receipt(ReceiptParams),
}

impl KnownMessage {
    pub fn method(&self) -> Method {
        match self {
            Self::Initialize(_) => Method::Initialize,
            Self::Resolve(_) => Method::Resolve,
            Self::EventsNotify(_) => Method::EventsNotify,
            Self::ContextChanged(_) => Method::ContextChanged,
            Self::Receipt(_) => Method::Receipt,
        }
    }

    pub fn parse(method: Method, params: Option<&Value>) -> Option<Self> {
        fn typed<T: DeserializeOwned>(params: Option<&Value>) -> Option<T> {
            T::deserialize(params?).ok()
        }

        Some(match method {
            Method::Initialize => Self::Initialize(typed(params)?),
            Method::Resolve => Self::Resolve(typed(params)?),
            Method::EventsNotify => Self::EventsNotify(typed(params)?),
            Method::ContextChanged => Self::ContextChanged(typed(params)?),
            Method::Receipt => Self::Receipt(typed(params)?),
        })
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum IgnoreDiagnostic {
    InvalidNotification,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum CloseReason {
    InvalidEnvelope,
    InvalidChange,
}

#[derive(Debug, Clone, PartialEq)]
pub enum MessageValidation {
    Valid {
        message: Box<KnownMessage>,
        id: Option<Id>,
    },
    Response(RpcEnvelope),
    Reject {
        id: Id,
        code: ErrorCode,
    },
    Ignore {
        diagnostic: Option<IgnoreDiagnostic>,
    },
    Close {
        reason: CloseReason,
    },
}

pub fn validate_message(raw: &Value) -> MessageValidation {
    let Ok(envelope) = RpcEnvelope::deserialize(raw) else {
        return MessageValidation::Close {
            reason: CloseReason::InvalidEnvelope,
        };
    };

    let (id, name, params) = match &envelope {
        RpcEnvelope::Request(r) => (Some(&r.id), r.method.as_str(), r.params.as_ref()),
        RpcEnvelope::Notification(n) => (None, n.method.as_str(), n.params.as_ref()),
        RpcEnvelope::Success(_) | RpcEnvelope::Error(_) => {
            return MessageValidation::Response(envelope);
        }
    };

    let Some(method) = Method::parse(name) else {
        return match id {
            Some(id) => MessageValidation::Reject {
                id: id.clone(),
                code: ErrorCode::MethodNotFound,
            },
            None => MessageValidation::Ignore { diagnostic: None },
        };
    };

    let parsed = KnownMessage::parse(method, params);

    match (parsed, id) {
        (Some(message), Some(id)) if method.is_request() => MessageValidation::Valid {
            message: Box::new(message),
            id: Some(id.clone()),
        },
        (Some(message), None) if !method.is_request() => MessageValidation::Valid {
            message: Box::new(message),
            id: None,
        },
        (_, Some(id)) => MessageValidation::Reject {
            id: id.clone(),
            code: ErrorCode::InvalidParams,
        },
        (_, None) if method == Method::ContextChanged => MessageValidation::Close {
            reason: CloseReason::InvalidChange,
        },
        (_, None) => MessageValidation::Ignore {
            diagnostic: Some(IgnoreDiagnostic::InvalidNotification),
        },
    }
}
