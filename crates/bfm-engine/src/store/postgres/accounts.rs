use crate::core::access::{
    Caller, CatalogScopes, EVERY_GRAPH, Grants, GraphName, Scopes, Token, User, UserKind,
};
use tokio_postgres::Row;

use super::{PostgresStore, store_error};
use crate::store::port::StoreError;

const UPSERT_USER: &str = "insert into users(id, kind, name, email, disabled_at) values ($1, $2, $3, $4, case when $5 then now() end) on conflict (id) do update set kind = excluded.kind, name = excluded.name, email = excluded.email, disabled_at = case when $5 then coalesce(users.disabled_at, now()) end";
const UPSERT_TOKEN: &str = "insert into tokens(id, hash, user_id, catalog, delegate, revoked_at) values ($1, $2, $3, $4, $5, case when $6 then now() end) on conflict (id) do update set hash = excluded.hash, user_id = excluded.user_id, catalog = excluded.catalog, delegate = excluded.delegate, revoked_at = case when $6 then coalesce(tokens.revoked_at, now()) end";
const DELETE_TOKENS: &str = "delete from tokens t where not exists (select 1 from unnest($1::text[], $2::text[]) as d(id, hash) where d.id = t.id and d.hash = t.hash)";
const DELETE_USERS: &str = "delete from users where not (id = any($1))";
const DELETE_GRANTS: &str = "delete from token_grants";
const INSERT_GRANT: &str = "insert into token_grants(token_id, graph, scopes) values ($1, $2, $3)";
const SELECT_CALLER: &str = "select u.id, u.kind, u.name, t.id, t.catalog, t.delegate, array(select g.graph from token_grants g where g.token_id = t.id order by g.graph), array(select g.scopes from token_grants g where g.token_id = t.id order by g.graph) from tokens t join users u on u.id = t.user_id where t.revoked_at is null and u.disabled_at is null and ";

fn bits(val: i16, what: &str) -> Result<u8, StoreError> {
    u8::try_from(val).map_err(|_| StoreError::message(format!("{what} are out of range")))
}

fn caller_of(row: &Row) -> Result<Caller, StoreError> {
    let kind: String = row.get(1);
    let delegate: bool = row.get(5);
    let graphs: Vec<String> = row.get(6);
    let held: Vec<i16> = row.get(7);
    let mut all = Scopes::default();
    let mut named = Vec::new();
    for (graph, val) in graphs.iter().zip(held) {
        let scopes = Scopes::from_bits(bits(val, "token grant scopes")?);
        if graph == EVERY_GRAPH {
            all = scopes;
            continue;
        }
        let name = GraphName::parse(graph)
            .ok_or_else(|| StoreError::message(format!("token grant names graph {graph}")))?;
        named.push((name, scopes));
    }
    Ok(Caller {
        user: row.get(0),
        kind: UserKind::parse(&kind)
            .ok_or_else(|| StoreError::message(format!("unknown user kind {kind}")))?,
        name: row.get(2),
        token: row.get(3),
        catalog: CatalogScopes::from_bits(bits(row.get(4), "token catalog scopes")?),
        grants: Grants::new(all, named),
        delegate,
    })
}

/// The accounts and bearer tokens of one installation, kept beside the graph
/// catalog in the `default` graph's schema.
#[derive(Clone)]
pub struct Accounts {
    default: PostgresStore,
}

impl Accounts {
    #[must_use]
    pub fn new(default: PostgresStore) -> Self {
        Self { default }
    }

    /// Makes the stored accounts, tokens and grants equal to the declared
    /// ones in one transaction: a row no longer declared is deleted, as is a
    /// token whose hash changed, and any other account or token row keeps the
    /// time it was first created, disabled or revoked.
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
                client
                    .execute(DELETE_GRANTS, &[])
                    .await
                    .map_err(store_error)?;
                for t in tokens {
                    client
                        .execute(
                            UPSERT_TOKEN,
                            &[
                                &t.id,
                                &t.hash,
                                &t.user,
                                &i16::from(t.catalog.bits()),
                                &t.delegate,
                                &t.revoked,
                            ],
                        )
                        .await
                        .map_err(store_error)?;
                    let every = (EVERY_GRAPH, t.grants.all());
                    let named = t.grants.named().iter().map(|(g, held)| (g.as_str(), *held));
                    for (graph, held) in std::iter::once(every).chain(named) {
                        if held.is_empty() {
                            continue;
                        }
                        client
                            .execute(INSERT_GRANT, &[&t.id, &graph, &i16::from(held.bits())])
                            .await
                            .map_err(store_error)?;
                    }
                }
                Ok(())
            })
            .await
    }

    /// The caller whose token hashes to `hash`; `None` for an unknown or
    /// revoked token and for a disabled user. Reads the tables on every call.
    pub async fn find(&self, hash: &str) -> Result<Option<Caller>, StoreError> {
        self.caller("t.hash = $1", hash).await
    }

    /// The caller token `id` belongs to now, under the rules of
    /// [`Accounts::find`].
    pub async fn resolve(&self, id: &str) -> Result<Option<Caller>, StoreError> {
        self.caller("t.id = $1", id).await
    }

    async fn caller(&self, by: &str, key: &str) -> Result<Option<Caller>, StoreError> {
        let row = self
            .default
            .backend()
            .work_client()
            .await?
            .client()
            .query_opt(&format!("{SELECT_CALLER}{by}"), &[&key])
            .await
            .map_err(store_error)?;
        row.as_ref().map(caller_of).transpose()
    }
}
