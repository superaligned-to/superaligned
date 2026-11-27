//! The local auth: every request on the loopback service is the local operator.

use std::sync::Arc;

use bfm_core::access::{Access, LOCAL, UserKind};
use bfm_worker::service::Origins;

use crate::pipeline::Head;
use crate::reply::Reply;
use crate::seam::{Admitted, Auth, Fut, Identity, Me};
use crate::transport::ParsedUrl;

/// Admits every protected request as the local operator, with every scope on
/// every graph.
#[derive(Default)]
pub struct LocalAuth;

impl LocalAuth {
    #[must_use]
    pub fn new() -> Self {
        Self
    }
}

/// Resolves every origin of queued work to the local operator.
#[must_use]
pub fn origins() -> Origins {
    Arc::new(|token| {
        Box::pin(async move {
            let mut access = Access::full(LOCAL);
            if !token.is_empty() {
                access.actor.token = token;
            }
            Ok(Some(access))
        })
    })
}

impl Identity for () {
    fn me(&self) -> Me<'_> {
        Me {
            id: LOCAL,
            name: LOCAL,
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
                access: Access::full(LOCAL),
                agent: None,
                bearer: false,
            })
        })
    }

    fn resolve<'a>(&'a self, token_id: &'a str) -> Fut<'a, Result<Option<Access>, Reply>> {
        Box::pin(async move {
            if token_id.is_empty() {
                return Ok(None);
            }
            let mut access = Access::full(LOCAL);
            access.actor.token = token_id.to_owned();
            Ok(Some(access))
        })
    }
}
