use serde_json::Value;

use crate::core::log;
use crate::server::seam::{Fail, code_of};

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Reply {
    pub status: u16,
    pub headers: Vec<(String, String)>,
    pub body: Vec<u8>,
}

impl Reply {
    #[must_use]
    pub fn empty(status: u16) -> Self {
        Self {
            status,
            headers: Vec::new(),
            body: Vec::new(),
        }
    }

    #[must_use]
    pub fn json(status: u16, val: &Value) -> Self {
        let body = val.to_string().into_bytes();
        Self {
            status,
            headers: vec![
                ("content-type".to_owned(), "application/json".to_owned()),
                ("content-length".to_owned(), body.len().to_string()),
            ],
            body,
        }
    }

    #[must_use]
    pub fn text(status: u16, content_type: &str, body: String) -> Self {
        let bytes = body.into_bytes();
        Self {
            status,
            headers: vec![
                ("content-type".to_owned(), content_type.to_owned()),
                ("content-length".to_owned(), bytes.len().to_string()),
            ],
            body: bytes,
        }
    }

    #[must_use]
    pub fn with_header(mut self, name: &str, val: &str) -> Self {
        self.headers.push((name.to_owned(), val.to_owned()));
        self
    }
}

#[must_use]
pub fn err_body(code: &str, msg: &str) -> Value {
    Value::Object(
        vec![(
            "error".to_owned(),
            Value::Object(
                vec![
                    ("code".to_owned(), Value::String(code.to_owned())),
                    ("message".to_owned(), Value::String(msg.to_owned())),
                ]
                .into_iter()
                .collect(),
            ),
        )]
        .into_iter()
        .collect(),
    )
}

#[must_use]
pub fn err_reply(status: u16, msg: &str) -> Reply {
    Reply::json(status, &err_body(code_of(status), msg))
}

/// The one body every unexpected failure answers; the detail stays in the log.
#[must_use]
pub fn internal_reply() -> Reply {
    Reply::json(500, &err_body("internal", &internal_msg()))
}

#[must_use]
pub fn internal_msg() -> String {
    match log::request_id() {
        Some(id) => format!("internal error; request id {id}"),
        None => "internal error".to_owned(),
    }
}

#[must_use]
pub fn fail_reply(fail: &Fail) -> Reply {
    if fail.code == "internal" {
        log::error(
            "server",
            "request failed",
            &[("error", Value::String(fail.message.clone()))],
        );
        return internal_reply();
    }
    let reply = Reply::json(fail.status, &err_body(fail.code, &fail.message));
    if fail.status == 429 {
        return reply.with_header("retry-after", RETRY_AFTER_SECS);
    }
    reply
}

const RETRY_AFTER_SECS: &str = "30";

const HARDENING: [(&str, &str); 3] = [
    ("content-security-policy", "frame-ancestors 'none'"),
    ("x-frame-options", "DENY"),
    ("x-content-type-options", "nosniff"),
];

pub(crate) fn harden(mut reply: Reply) -> Reply {
    let hardening = HARDENING
        .iter()
        .map(|(k, v)| ((*k).to_owned(), (*v).to_owned()));
    reply.headers.splice(0..0, hardening);
    reply
}

/// The reply for a browser navigation to a path the API does not serve.
#[must_use]
pub fn not_found() -> Reply {
    harden(err_reply(404, "not found"))
}

#[cfg(test)]
mod tests {
    use super::err_reply;

    #[test]
    fn errors_are_json_with_the_requested_status() {
        let reply = err_reply(400, "bad request");
        assert_eq!(reply.status, 400);
        assert_eq!(
            reply.body,
            br#"{"error":{"code":"invalid_request","message":"bad request"}}"#
        );
    }
}
