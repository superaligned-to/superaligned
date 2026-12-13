use crate::core::access::{
    Caller, CatalogScope, CatalogScopes, Grants, GraphName, Scope, Scopes, Token, User, UserKind,
    token_hash,
};

use super::{Accounts, PostgresOptions, PostgresStore, open_postgres_storage};

fn target() -> Option<(String, String)> {
    let Some(url) = crate::core::compat::env_var("SUPERALIGNED_TEST_DATABASE_URL") else {
        eprintln!("PostgreSQL accounts test skipped: SUPERALIGNED_TEST_DATABASE_URL is unset");
        return None;
    };
    Some((url, format!("t_{}", uuid::Uuid::new_v4().simple())))
}

async fn open(url: &str, schema: &str) -> PostgresStore {
    open_postgres_storage(PostgresOptions {
        url: url.to_owned(),
        schema: Some(schema.to_owned()),
        pool_max: None,
        index: crate::store::port::EmbeddingIndex::Scan,
    })
    .await
    .unwrap_or_else(|e| panic!("{e}"))
}

fn user(id: &str, kind: UserKind, disabled: bool) -> User {
    User {
        id: id.to_owned(),
        kind,
        name: format!("{id} name"),
        email: (kind == UserKind::User).then(|| format!("{id}@example.com")),
        disabled,
    }
}

fn token(id: &str, user: &str, admin: bool, revoked: bool) -> Token {
    let catalog = CatalogScopes::default();
    Token {
        id: id.to_owned(),
        user: user.to_owned(),
        hash: token_hash(&format!("secret-of-{id}")),
        catalog: if admin {
            catalog.with(CatalogScope::Admin)
        } else {
            catalog
        },
        grants: Grants::default(),
        revoked,
        delegate: false,
    }
}

fn graph(name: &str) -> GraphName {
    GraphName::parse(name).unwrap_or_else(|| panic!("{name} is a graph name"))
}

fn scopes(held: &[Scope]) -> Scopes {
    held.iter().copied().fold(Scopes::default(), Scopes::with)
}

async fn find(accounts: &Accounts, id: &str) -> Option<Caller> {
    accounts
        .find(&token_hash(&format!("secret-of-{id}")))
        .await
        .unwrap_or_else(|e| panic!("{e}"))
}

async fn load(accounts: &Accounts, users: &[User], tokens: &[Token]) {
    accounts
        .load(users, tokens)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
}

async fn stamp(store: &PostgresStore, sql: &str) -> Option<String> {
    store
        .backend()
        .work_client()
        .await
        .unwrap_or_else(|e| panic!("{e}"))
        .client()
        .query_one(sql, &[])
        .await
        .unwrap_or_else(|e| panic!("{sql}: {e}"))
        .get(0)
}

#[tokio::test]
async fn a_token_resolves_until_it_is_revoked_its_user_disabled_or_either_removed() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let accounts = Accounts::new(store.clone());
    assert_eq!(find(&accounts, "t-ada").await, None);

    let ada = user("ada", UserKind::User, false);
    let bot = user("bot", UserKind::Service, false);
    load(
        &accounts,
        &[ada.clone(), bot.clone()],
        &[
            token("t-ada", "ada", true, false),
            token("t-bot", "bot", false, false),
        ],
    )
    .await;
    assert_eq!(
        find(&accounts, "t-ada").await,
        Some(Caller {
            user: "ada".to_owned(),
            kind: UserKind::User,
            name: "ada name".to_owned(),
            token: "t-ada".to_owned(),
            catalog: CatalogScopes::default().with(CatalogScope::Admin),
            grants: Grants::default(),
            delegate: false,
        })
    );
    let found = find(&accounts, "t-bot").await;
    assert_eq!(found.as_ref().map(|c| c.kind), Some(UserKind::Service));
    assert_eq!(
        found.map(|c| c.catalog.has(CatalogScope::Admin)),
        Some(false)
    );
    assert_eq!(find(&accounts, "t-nobody").await, None);

    let reopened = open(&url, &schema).await;
    assert!(
        find(&Accounts::new(reopened.clone()), "t-ada")
            .await
            .is_some()
    );
    reopened.close().await.unwrap_or_else(|e| panic!("{e}"));

    let both = [ada.clone(), bot.clone()];
    load(
        &accounts,
        &both,
        &[
            token("t-ada", "ada", true, true),
            token("t-bot", "bot", false, false),
        ],
    )
    .await;
    assert_eq!(find(&accounts, "t-ada").await, None);
    assert!(find(&accounts, "t-bot").await.is_some());
    const REVOKED: &str = "select revoked_at::text from tokens where id = 't-ada'";
    let first = stamp(&store, REVOKED).await;
    assert!(first.is_some());
    load(
        &accounts,
        &both,
        &[
            token("t-ada", "ada", true, true),
            token("t-bot", "bot", false, false),
        ],
    )
    .await;
    assert_eq!(stamp(&store, REVOKED).await, first);

    load(
        &accounts,
        &[ada.clone(), user("bot", UserKind::Service, true)],
        &[
            token("t-ada", "ada", true, false),
            token("t-bot", "bot", false, false),
        ],
    )
    .await;
    assert!(find(&accounts, "t-ada").await.is_some());
    assert_eq!(find(&accounts, "t-bot").await, None);

    load(&accounts, &[ada], &[]).await;
    assert_eq!(find(&accounts, "t-ada").await, None);
    load(&accounts, &[], &[]).await;
    const USERS: &str = "select count(*)::text from users";
    assert_eq!(stamp(&store, USERS).await.as_deref(), Some("0"));

    store.close().await.unwrap_or_else(|e| panic!("{e}"));
    crate::store::tests_support::drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn a_removed_user_loses_its_tokens_hashes_may_move_and_a_shared_hash_is_refused() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let accounts = Accounts::new(store.clone());
    let ada = user("ada", UserKind::User, false);
    load(
        &accounts,
        std::slice::from_ref(&ada),
        &[token("t-ada", "ada", false, false)],
    )
    .await;
    load(&accounts, &[], &[]).await;
    assert_eq!(find(&accounts, "t-ada").await, None);

    let (mut one, mut two) = (
        token("t-one", "ada", false, false),
        token("t-two", "ada", true, false),
    );
    load(
        &accounts,
        std::slice::from_ref(&ada),
        &[one.clone(), two.clone()],
    )
    .await;
    std::mem::swap(&mut one.hash, &mut two.hash);
    load(&accounts, std::slice::from_ref(&ada), &[one, two]).await;
    assert_eq!(
        find(&accounts, "t-one").await.map(|c| c.token).as_deref(),
        Some("t-two")
    );
    assert_eq!(
        find(&accounts, "t-two")
            .await
            .map(|c| c.catalog.has(CatalogScope::Admin)),
        Some(false)
    );
    load(&accounts, &[], &[]).await;

    let mut twin = token("t-twin", "ada", false, false);
    twin.hash = token_hash("secret-of-t-ada");
    let refused = accounts
        .load(&[ada], &[token("t-ada", "ada", false, false), twin])
        .await;
    assert!(refused.is_err());
    assert_eq!(find(&accounts, "t-ada").await, None);

    store.close().await.unwrap_or_else(|e| panic!("{e}"));
    crate::store::tests_support::drop_schema(&url, &schema).await;
}

#[tokio::test]
async fn a_token_holds_the_grants_declared_for_it_and_a_dropped_graph_takes_its_rows() {
    let Some((url, schema)) = target() else {
        return;
    };
    let store = open(&url, &schema).await;
    let accounts = Accounts::new(store.clone());
    let ada = user("ada", UserKind::User, false);
    let name = format!("g{}", &uuid::Uuid::new_v4().simple().to_string()[..12]);
    let held = Grants::new(
        scopes(&[Scope::Read]),
        vec![
            (graph("default"), scopes(&[Scope::Write, Scope::Lifecycle])),
            (graph(&name), Scopes::ALL),
        ],
    );
    let mut wide = token("t-wide", "ada", false, false);
    wide.grants = held.clone();
    wide.delegate = true;
    let bare = token("t-bare", "ada", true, false);
    load(
        &accounts,
        std::slice::from_ref(&ada),
        &[wide.clone(), bare.clone()],
    )
    .await;
    let found = find(&accounts, "t-wide").await;
    assert_eq!(found.as_ref().map(|c| &c.grants), Some(&held));
    assert_eq!(found.as_ref().map(|c| c.delegate), Some(true));
    assert!(
        found
            .as_ref()
            .is_some_and(|c| c.access().delegate && !bare_access_delegate(&bare))
    );
    assert_eq!(
        found.map(|c| c.access().grants.on(&graph("default"))),
        Some(scopes(&[Scope::Read, Scope::Write, Scope::Lifecycle]))
    );
    assert_eq!(
        find(&accounts, "t-bare").await.map(|c| c.grants),
        Some(Grants::default()),
        "catalog admin implies no graph scope"
    );
    let resolved = accounts
        .resolve("t-wide")
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    assert_eq!(resolved, find(&accounts, "t-wide").await);
    let absent = accounts.resolve("t-none").await;
    assert_eq!(absent.unwrap_or_else(|e| panic!("{e}")), None);

    let graphs = super::Graphs::new(store.clone());
    graphs
        .create_graph(&name)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    graphs
        .drop_graph(&name)
        .await
        .unwrap_or_else(|e| panic!("{e}"));
    let kept = Grants::new(
        scopes(&[Scope::Read]),
        vec![(graph("default"), scopes(&[Scope::Write, Scope::Lifecycle]))],
    );
    assert_eq!(
        find(&accounts, "t-wide").await.map(|c| c.grants),
        Some(kept)
    );

    wide.grants = Grants::new(Scopes::default(), vec![(graph("default"), Scopes::ALL)]);
    wide.revoked = true;
    load(&accounts, std::slice::from_ref(&ada), &[wide.clone(), bare]).await;
    let revoked = accounts.resolve("t-wide").await;
    assert_eq!(revoked.unwrap_or_else(|e| panic!("{e}")), None);
    wide.revoked = false;
    wide.delegate = false;
    load(&accounts, std::slice::from_ref(&ada), &[wide]).await;
    assert_eq!(
        find(&accounts, "t-wide").await.map(|c| c.delegate),
        Some(false)
    );
    assert_eq!(
        find(&accounts, "t-wide").await.map(|c| c.grants.all()),
        Some(Scopes::default()),
        "a grant no longer declared is gone"
    );
    const ORPHANS: &str = "select count(*)::text from token_grants where token_id = 't-bare'";
    assert_eq!(stamp(&store, ORPHANS).await.as_deref(), Some("0"));

    store.close().await.unwrap_or_else(|e| panic!("{e}"));
    crate::store::tests_support::drop_schema(&url, &schema).await;
}

fn bare_access_delegate(token: &Token) -> bool {
    token.delegate
}
