//! The local auth: every request on the loopback service is the local operator.

use crate::core::access::{Access, LOCAL, UserKind};

use crate::server::pipeline::Head;
use crate::server::reply::Reply;
use crate::server::seam::{Admitted, Auth, Fut, Identity, Me};
use crate::server::transport::ParsedUrl;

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
