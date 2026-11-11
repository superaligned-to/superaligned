//! The OSS gate: every request on the loopback service is the local operator.

use memory_core::access::Capabilities;
use memory_core::js_json::JsonValue;

use crate::pipeline::Head;
use crate::reply::Reply;
use crate::seam::{AccessRequest, Admitted, Fail, Fut, Gate, Grant};
use crate::transport::ParsedUrl;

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
        _head: &'a Head,
        _url: &'a ParsedUrl,
    ) -> Fut<'a, Result<Admitted<()>, Reply>> {
        Box::pin(async move {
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
