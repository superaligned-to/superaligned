//! The local auth: every request on the loopback service is the local operator.

use bfm_core::access::{Capabilities, UserKind};
use bfm_core::namespaces::NAMESPACE;

use crate::pipeline::Head;
use crate::reply::Reply;
use crate::seam::{AccessRequest, Admitted, Auth, Fail, Fut, Grant, Identity, Me};
use crate::transport::ParsedUrl;

/// Admits every protected request as the local administrator.
#[derive(Default)]
pub struct LocalAuth;

impl LocalAuth {
    #[must_use]
    pub fn new() -> Self {
        Self
    }

    fn grant(&self, req: &AccessRequest<'_>) -> Result<Grant, Fail> {
        let args = if req.rpc {
            req.body
                .get("params")
                .and_then(|params| params.get("arguments"))
        } else {
            Some(req.body)
        };
        let named = req.url.get("namespace").is_some()
            || args
                .and_then(|args| args.get("namespace"))
                .is_some_and(|ns| !ns.is_null());
        if named {
            return Err(Fail::range("namespaces were removed"));
        }

        Ok(self.admin("local"))
    }

    fn admin(&self, token_id: &str) -> Grant {
        Grant {
            token_id: token_id.to_owned(),
            read_namespaces: vec![NAMESPACE.to_owned()],
            write_namespace: NAMESPACE.to_owned(),
            capabilities: Capabilities { admin: true },
            agent: None,
        }
    }
}

impl Identity for () {
    fn me(&self) -> Me<'_> {
        Me {
            id: "local",
            name: "local",
            kind: UserKind::User,
        }
    }
}

impl Auth for LocalAuth {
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

    fn internal(&self, token_id: &str) -> Grant {
        self.admin(token_id)
    }

    fn aclp_authorization(&self) -> Option<String> {
        None
    }
}
