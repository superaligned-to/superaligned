//! The token auth: every request carries the bearer token of a stored account.

use bfm_core::access::{Caller, CatalogScope, token_hash};
use bfm_core::log;
use bfm_service::random::{OsRandomness, Randomness, hex_lower};
use bfm_store::postgres::Accounts;
use serde_json::Value;

use crate::local::{grant, refuse_namespace};
use crate::pipeline::Head;
use crate::reply::{Reply, err_reply};
use crate::seam::{AccessRequest, Admitted, Auth, Fail, Fut, Grant, Identity, Me};
use crate::transport::ParsedUrl;

/// Admits a request whose bearer token hashes to a stored token that is not
/// revoked, of a user that is not disabled. The tables are read on every
/// request, so a revocation applies to the next one.
pub struct TokenAuth {
    accounts: Accounts,
    aclp: String,
}

impl TokenAuth {
    /// The ACLP credential is random and handed to no one: the listener takes
    /// one fixed value and cannot tell callers apart.
    #[must_use]
    pub fn new(accounts: Accounts) -> Self {
        Self {
            accounts,
            aclp: format!("Bearer {}", hex_lower(&OsRandomness.bytes(32))),
        }
    }
}

fn bearer(head: &Head) -> Option<&str> {
    let (scheme, token) = head.header("authorization")?.split_once(' ')?;
    let shaped = scheme.eq_ignore_ascii_case("bearer")
        && !token.is_empty()
        && token.bytes().all(|b| b.is_ascii_graphic());
    shaped.then_some(token)
}

fn refusal() -> Reply {
    err_reply(401, "a valid bearer token is required").with_header("www-authenticate", "Bearer")
}

impl Identity for Caller {
    fn me(&self) -> Me<'_> {
        Me {
            id: &self.user,
            name: &self.name,
            kind: self.kind,
        }
    }
}

impl Auth for TokenAuth {
    type Principal = Caller;

    fn authenticate<'a>(
        &'a self,
        head: &'a Head,
        _url: &'a ParsedUrl,
    ) -> Fut<'a, Result<Admitted<Caller>, Reply>> {
        Box::pin(async move {
            let Some(token) = bearer(head) else {
                return Err(refusal());
            };
            match self.accounts.find(&token_hash(token)).await {
                Ok(Some(caller)) => Ok(Admitted {
                    principal: caller,
                    bearer: true,
                }),
                Ok(None) => Err(refusal()),
                Err(err) => {
                    log::error(
                        "server",
                        "token lookup failed",
                        &[("error", Value::String(err.to_string()))],
                    );
                    Err(err_reply(503, "authentication is unavailable"))
                }
            }
        })
    }

    fn access<'a>(
        &'a self,
        principal: &'a Caller,
        req: &'a AccessRequest<'a>,
    ) -> Fut<'a, Result<Grant, Fail>> {
        Box::pin(async move {
            refuse_namespace(req)?;
            Ok(grant(
                &principal.token,
                principal.catalog.has(CatalogScope::Admin),
            ))
        })
    }

    fn internal(&self, token_id: &str) -> Grant {
        grant(token_id, false)
    }

    fn aclp_authorization(&self) -> Option<String> {
        Some(self.aclp.clone())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn head(authorization: Option<&str>) -> Head {
        Head {
            method: "GET".to_owned(),
            target: "/v1/me".to_owned(),
            headers: authorization
                .map(|val| ("authorization".to_owned(), val.to_owned()))
                .into_iter()
                .collect(),
            peer_ip: "127.0.0.1".to_owned(),
        }
    }

    #[test]
    fn only_a_single_bearer_credential_yields_a_token() {
        assert_eq!(
            bearer(&head(Some("Bearer abc.DEF-123_~+/="))),
            Some("abc.DEF-123_~+/=")
        );
        assert_eq!(bearer(&head(Some("bearer abc"))), Some("abc"));
        for malformed in [
            None,
            Some(""),
            Some("Bearer"),
            Some("Bearer "),
            Some("Bearer  abc"),
            Some("Bearer abc def"),
            Some("Bearer abc, Bearer def"),
            Some("Bearer abc\tdef"),
            Some("Basic YWRhOmFkYQ=="),
            Some("Token abc"),
            Some("abc"),
        ] {
            assert_eq!(bearer(&head(malformed)), None, "{malformed:?}");
        }
    }

    #[test]
    fn the_refusal_is_a_401_challenge_that_names_no_cause() {
        let reply = refusal();
        assert_eq!(reply.status, 401);
        assert!(
            reply
                .headers
                .contains(&("www-authenticate".to_owned(), "Bearer".to_owned()))
        );
        assert_eq!(
            reply.body,
            br#"{"error":{"code":"unauthenticated","message":"a valid bearer token is required"}}"#
        );
    }
}
