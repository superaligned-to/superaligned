use bfm_core::js_json::JsonValue;

use crate::seam::{Fail, code_of};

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
    pub fn json(status: u16, val: &JsonValue) -> Self {
        let body = val.to_json_string().into_bytes();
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
    pub fn with_header(mut self, name: &str, val: &str) -> Self {
        self.headers.push((name.to_owned(), val.to_owned()));
        self
    }
}

#[must_use]
pub fn err_body(code: &str, msg: &str) -> JsonValue {
    JsonValue::Object(vec![(
        "error".to_owned(),
        JsonValue::Object(vec![
            ("code".to_owned(), JsonValue::String(code.to_owned())),
            ("message".to_owned(), JsonValue::String(msg.to_owned())),
        ]),
    )])
}

#[must_use]
pub fn err_reply(status: u16, msg: &str) -> Reply {
    Reply::json(status, &err_body(code_of(status), msg))
}

#[must_use]
pub fn fail_reply(fail: &Fail) -> Reply {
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
