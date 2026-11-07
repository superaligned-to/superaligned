//! The OSS gate: every request on the loopback service is the local operator.

use memory_core::access::Capabilities;
use memory_core::js_json::JsonValue;

use crate::pipeline::Head;
use crate::reply::{Reply, err_reply};
use crate::seam::{AccessRequest, Admitted, Fail, Fut, Gate, Grant};
use crate::transport::ParsedUrl;

const REMOVED_FIELDS: [&str; 5] = ["scope", "forceOwner", "force_owner", "owner", "tier"];

/// Admits every protected request as the local administrator over the
/// configured namespaces.
pub struct LocalGate {
    read_namespaces: Vec<String>,
    write_namespace: String,
}

impl LocalGate {
    #[must_use]
    pub fn new(read_namespaces: Vec<String>, write_namespace: String) -> Self {
        Self {
            read_namespaces,
            write_namespace,
        }
    }

    fn grant(&self, req: &AccessRequest<'_>) -> Result<Grant, Fail> {
        if let Some(name) = removed_policy_field(req.url, req.body, req.rpc) {
            return Err(Fail::range(format!(
                "{name} is not a supported request field"
            )));
        }

        let selected = match requested_namespace(req.url, req.body, req.rpc)? {
            None => None,
            Some(requested) => Some(
                self.read_namespaces
                    .iter()
                    .find(|namespace| namespace.as_str() == requested)
                    .ok_or_else(|| {
                        Fail::new(404, format!("namespace {requested:?} is not configured"))
                    })?,
            ),
        };

        Ok(Grant {
            token_id: "local".to_owned(),
            read_namespaces: selected
                .map_or_else(|| self.read_namespaces.clone(), |n| vec![n.clone()]),
            write_namespace: selected.unwrap_or(&self.write_namespace).clone(),
            capabilities: Capabilities { admin: true },
            agent: None,
        })
    }
}

impl Gate for LocalGate {
    type Principal = ();

    fn authenticate<'a>(
        &'a self,
        head: &'a Head,
        _url: &'a ParsedUrl,
    ) -> Fut<'a, Result<Admitted<()>, Reply>> {
        Box::pin(async move {
            if has_removed_scope_header(head) {
                return Err(err_reply(400, "scope is not a supported request field"));
            }
            Ok(Admitted {
                principal: (),
                bearer: false,
            })
        })
    }

    fn access<'a>(
        &'a self,
        _principal: &'a (),
        req: &'a AccessRequest<'a>,
    ) -> Fut<'a, Result<Grant, Fail>> {
        Box::pin(async move { self.grant(req) })
    }
}

fn has_removed_scope_header(head: &Head) -> bool {
    head.headers
        .iter()
        .any(|(name, _)| name == "x-memory-scope")
}

fn removed_policy_field(url: &ParsedUrl, body: &JsonValue, rpc: bool) -> Option<&'static str> {
    for name in REMOVED_FIELDS {
        if url.get(name).is_some() || body.get(name).is_some() {
            return Some(name);
        }
    }

    if rpc {
        let arguments = body.get("params").and_then(|p| p.get("arguments"));
        for name in REMOVED_FIELDS {
            if arguments.and_then(|a| a.get(name)).is_some() {
                return Some(name);
            }
        }
    }

    None
}

fn requested_namespace<'a>(
    url: &'a ParsedUrl,
    body: &'a JsonValue,
    rpc: bool,
) -> Result<Option<&'a str>, Fail> {
    if !rpc {
        if body.get("namespace").is_some() {
            return Err(Fail::range(
                "namespace goes in the query string (?namespace=)",
            ));
        }
        return Ok(url.get("namespace"));
    }

    match body
        .get("params")
        .and_then(|params| params.get("arguments"))
        .and_then(|args| args.get("namespace"))
    {
        None | Some(JsonValue::Null) => Ok(url.get("namespace")),
        Some(JsonValue::String(namespace)) => Ok(Some(namespace)),
        Some(_) => Err(Fail::range("namespace must be a string")),
    }
}

#[cfg(test)]
mod tests {
    use super::{Head, has_removed_scope_header, removed_policy_field};
    use crate::transport::ParsedUrl;
    use memory_core::js_json::JsonValue;

    fn url(target: &str) -> ParsedUrl {
        let (path, query) = target.split_once('?').unwrap_or((target, ""));
        ParsedUrl::parse(path, query).unwrap_or_else(|| panic!("valid request URL"))
    }

    #[test]
    fn rejects_removed_policy_fields_in_query_body_and_mcp_arguments() {
        let empty = JsonValue::Object(Vec::new());
        for name in ["scope", "forceOwner", "force_owner", "owner", "tier"] {
            assert_eq!(
                removed_policy_field(&url(&format!("/v1/memories?{name}=x")), &empty, false),
                Some(name)
            );

            let body = JsonValue::Object(vec![(name.to_owned(), JsonValue::Null)]);
            assert_eq!(
                removed_policy_field(&url("/v1/memories"), &body, false),
                Some(name)
            );
        }

        let args = JsonValue::Object(vec![("owner".to_owned(), JsonValue::Null)]);
        let body = JsonValue::Object(vec![(
            "params".to_owned(),
            JsonValue::Object(vec![("arguments".to_owned(), args)]),
        )]);
        assert_eq!(
            removed_policy_field(&url("/mcp"), &body, true),
            Some("owner")
        );
    }

    #[test]
    fn rejects_removed_scope_header() {
        let head = Head {
            method: "GET".to_owned(),
            target: "/v1/health".to_owned(),
            headers: vec![("x-memory-scope".to_owned(), "personal".to_owned())],
            peer_ip: "127.0.0.1".to_owned(),
        };
        assert!(has_removed_scope_header(&head));
    }
}
