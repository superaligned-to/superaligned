use bfm_core::access::{Caller, CatalogScopes, Token, User, UserKind};

use super::{PostgresStore, store_error};
use crate::port::StoreError;

const UPSERT_USER: &str = "insert into users(id, kind, name, email, disabled_at) values ($1, $2, $3, $4, case when $5 then now() end) on conflict (id) do update set kind = excluded.kind, name = excluded.name, email = excluded.email, disabled_at = case when $5 then coalesce(users.disabled_at, now()) end";
const UPSERT_TOKEN: &str = "insert into tokens(id, hash, user_id, catalog, revoked_at) values ($1, $2, $3, $4, case when $5 then now() end) on conflict (id) do update set hash = excluded.hash, user_id = excluded.user_id, catalog = excluded.catalog, revoked_at = case when $5 then coalesce(tokens.revoked_at, now()) end";
const DELETE_TOKENS: &str = "delete from tokens t where not exists (select 1 from unnest($1::text[], $2::text[]) as d(id, hash) where d.id = t.id and d.hash = t.hash)";
const DELETE_USERS: &str = "delete from users where not (id = any($1))";
const SELECT_CALLER: &str = "select u.id, u.kind, u.name, t.id, t.catalog from tokens t join users u on u.id = t.user_id where t.hash = $1 and t.revoked_at is null and u.disabled_at is null";

/// The accounts and bearer tokens of one installation, kept beside the graph
/// catalog in the `default` graph's schema.
pub struct Accounts {
    default: PostgresStore,
}

impl Accounts {
    #[must_use]
    pub fn new(default: PostgresStore) -> Self {
        Self { default }
    }

    /// Makes the stored accounts and tokens equal to the declared ones in one
    /// transaction: a row no longer declared is deleted, as is a token whose
    /// hash changed, and any other row keeps the time it was first created,
    /// disabled or revoked.
    pub async fn load(&self, users: &[User], tokens: &[Token]) -> Result<(), StoreError> {
        let backend = self.default.backend();
        backend
            .transaction_result(|| async {
                let client = backend.active_client()?;
                let kept: Vec<&str> = tokens.iter().map(|t| t.id.as_str()).collect();
                let hashes: Vec<&str> = tokens.iter().map(|t| t.hash.as_str()).collect();
                client
                    .execute(DELETE_TOKENS, &[&kept, &hashes])
                    .await
                    .map_err(store_error)?;
                let kept: Vec<&str> = users.iter().map(|u| u.id.as_str()).collect();
                client
                    .execute(DELETE_USERS, &[&kept])
                    .await
                    .map_err(store_error)?;
                for u in users {
                    client
                        .execute(
                            UPSERT_USER,
                            &[&u.id, &u.kind.as_str(), &u.name, &u.email, &u.disabled],
                        )
                        .await
                        .map_err(store_error)?;
                }
                for t in tokens {
                    client
                        .execute(
                            UPSERT_TOKEN,
                            &[
                                &t.id,
                                &t.hash,
                                &t.user,
                                &i16::from(t.catalog.bits()),
                                &t.revoked,
                            ],
                        )
                        .await
                        .map_err(store_error)?;
                }
                Ok(())
            })
            .await
    }

    /// The caller whose token hashes to `hash`; `None` for an unknown or
    /// revoked token and for a disabled user. Reads the tables on every call.
    pub async fn find(&self, hash: &str) -> Result<Option<Caller>, StoreError> {
        let row = self
            .default
            .backend()
            .work_client()
            .await?
            .client()
            .query_opt(SELECT_CALLER, &[&hash])
            .await
            .map_err(store_error)?;
        let Some(row) = row else {
            return Ok(None);
        };
        let kind: String = row.get(1);
        let catalog: i16 = row.get(4);
        Ok(Some(Caller {
            user: row.get(0),
            kind: UserKind::parse(&kind)
                .ok_or_else(|| StoreError::message(format!("unknown user kind {kind}")))?,
            name: row.get(2),
            token: row.get(3),
            catalog: CatalogScopes::from_bits(
                u8::try_from(catalog)
                    .map_err(|_| StoreError::message("token catalog scopes are out of range"))?,
            ),
        }))
    }
}
