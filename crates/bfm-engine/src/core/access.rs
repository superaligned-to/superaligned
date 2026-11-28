use std::marker::PhantomData;

use sha2::{Digest, Sha256};

/// A request's resolved authority to use the memory engine.
///
/// Composition layers resolve transport and identity policy into this value
/// once, then pass it through engine operations. It contains no policy for
/// interpreting namespace names.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccessContext<'a> {
    pub token_id: &'a str,
    pub read_namespaces: &'a [String],
    pub write_namespace: &'a str,
    pub capabilities: Capabilities,
}

/// Generic operation capabilities granted by the composition layer.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Capabilities {
    pub admin: bool,
}

impl AccessContext<'_> {
    #[must_use]
    pub fn can_read(&self, namespace: &str) -> bool {
        self.read_namespaces
            .iter()
            .any(|authorized| authorized == namespace)
    }

    #[must_use]
    pub fn can_write(&self, namespace: &str) -> bool {
        self.write_namespace == namespace
    }
}

/// What a token may do on one graph. No scope implies another. The
/// discriminant is the scope's bit in a [`Scopes`] set.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Scope {
    Read = 1,
    Write = 2,
    Lifecycle = 4,
    OntologyAdmin = 8,
    Erase = 16,
}

impl Scope {
    pub const ALL: [Self; 5] = [
        Self::Read,
        Self::Write,
        Self::Lifecycle,
        Self::OntologyAdmin,
        Self::Erase,
    ];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Read => "read",
            Self::Write => "write",
            Self::Lifecycle => "lifecycle",
            Self::OntologyAdmin => "ontology-admin",
            Self::Erase => "erase",
        }
    }

    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|scope| scope.as_str() == name)
    }
}

/// The scopes a token holds on one graph, as the bit set
/// `token_grants.scopes` stores.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Scopes(u8);

impl Scopes {
    pub const ALL: Self = Self(31);

    #[must_use]
    pub const fn from_bits(bits: u8) -> Self {
        Self(bits & Self::ALL.0)
    }

    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    #[must_use]
    pub const fn with(self, scope: Scope) -> Self {
        Self(self.0 | scope as u8)
    }

    #[must_use]
    pub const fn has(self, scope: Scope) -> bool {
        self.0 & scope as u8 != 0
    }

    #[must_use]
    pub const fn union(self, other: Self) -> Self {
        Self(self.0 | other.0)
    }

    #[must_use]
    pub const fn intersect(self, other: Self) -> Self {
        Self(self.0 & other.0)
    }

    #[must_use]
    pub const fn is_empty(self) -> bool {
        self.0 == 0
    }

    #[must_use]
    pub fn names(self) -> Vec<&'static str> {
        Scope::ALL
            .into_iter()
            .filter(|scope| self.has(*scope))
            .map(Scope::as_str)
            .collect()
    }
}

/// A scope over the whole deployment rather than one graph. The discriminant
/// is the scope's bit in a [`CatalogScopes`] set.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogScope {
    GraphCreate = 1,
    Admin = 2,
}

impl CatalogScope {
    pub const ALL: [Self; 2] = [Self::GraphCreate, Self::Admin];

    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::GraphCreate => "graph-create",
            Self::Admin => "admin",
        }
    }

    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        Self::ALL.into_iter().find(|scope| scope.as_str() == name)
    }
}

/// The catalog scopes one token holds, as the bit set `tokens.catalog` stores.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CatalogScopes(u8);

impl CatalogScopes {
    pub const ALL: Self = Self(3);

    #[must_use]
    pub const fn from_bits(bits: u8) -> Self {
        Self(bits)
    }

    #[must_use]
    pub const fn bits(self) -> u8 {
        self.0
    }

    #[must_use]
    pub const fn with(self, scope: CatalogScope) -> Self {
        Self(self.0 | scope as u8)
    }

    #[must_use]
    pub const fn has(self, scope: CatalogScope) -> bool {
        self.0 & scope as u8 != 0
    }
}

/// The grant row that covers every graph, present and future. It is not a
/// valid [`GraphName`].
pub const EVERY_GRAPH: &str = "*";

/// The name of a graph: `/^[a-z][a-z0-9_]{0,62}$/`, the shape of the
/// PostgreSQL schema that holds it.
#[derive(Clone, Debug, PartialEq, Eq, Hash)]
pub struct GraphName(String);

impl GraphName {
    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        let mut bytes = name.bytes();
        let shaped = bytes.next().is_some_and(|b| b.is_ascii_lowercase())
            && name.len() <= 63
            && bytes.all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_');
        shaped.then(|| Self(name.to_owned()))
    }

    #[must_use]
    pub fn as_str(&self) -> &str {
        &self.0
    }
}

/// The graph every deployment holds.
impl Default for GraphName {
    fn default() -> Self {
        Self("default".to_owned())
    }
}

impl std::fmt::Display for GraphName {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

/// The scopes a token holds per graph. A token's scopes on a graph are the
/// union of its [`EVERY_GRAPH`] row and the rows that name the graph.
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct Grants {
    all: Scopes,
    named: Vec<(GraphName, Scopes)>,
}

impl Grants {
    #[must_use]
    pub fn new(all: Scopes, named: Vec<(GraphName, Scopes)>) -> Self {
        Self { all, named }
    }

    /// The scopes of the [`EVERY_GRAPH`] row.
    #[must_use]
    pub fn all(&self) -> Scopes {
        self.all
    }

    #[must_use]
    pub fn named(&self) -> &[(GraphName, Scopes)] {
        &self.named
    }

    #[must_use]
    pub fn on(&self, graph: &GraphName) -> Scopes {
        self.named
            .iter()
            .filter(|(name, _)| name == graph)
            .fold(self.all, |held, (_, scopes)| held.union(*scopes))
    }

    /// The scopes held on at least one graph.
    #[must_use]
    pub fn any(&self) -> Scopes {
        self.named
            .iter()
            .fold(self.all, |held, (_, scopes)| held.union(*scopes))
    }

    /// The scopes both sets hold, graph by graph.
    #[must_use]
    pub fn intersect(&self, other: &Self) -> Self {
        let mut named: Vec<(GraphName, Scopes)> = Vec::new();
        for (graph, _) in self.named.iter().chain(&other.named) {
            let both = self.on(graph).intersect(other.on(graph));
            if !both.is_empty() && !named.iter().any(|(name, _)| name == graph) {
                named.push((graph.clone(), both));
            }
        }
        Self {
            all: self.all.intersect(other.all),
            named,
        }
    }
}

/// The principal ids the engine keeps for callers that hold no stored account.
pub const LOCAL: &str = "local";
pub const WORKER: &str = "worker";
pub const RESERVED_IDS: [&str; 2] = [LOCAL, WORKER];

/// The account and token a request was submitted with. The values are ids,
/// never secrets.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub struct Origin {
    pub principal: String,
    pub token: String,
}

/// Who a write, a log entry or an audit entry is stamped with: `principal`
/// is a `users.id` or a reserved id, `token` a `tokens.id`.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize)]
#[serde(rename_all = "camelCase")]
pub struct Actor {
    pub principal: String,
    pub token: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub on_behalf_of: Option<Origin>,
}

impl Actor {
    /// Whom the act is attributed to: the origin acted for when there is one,
    /// the actor itself otherwise.
    #[must_use]
    pub fn origin(&self) -> Origin {
        self.on_behalf_of.clone().unwrap_or_else(|| Origin {
            principal: self.principal.clone(),
            token: self.token.clone(),
        })
    }
}

/// Why an [`Access`] was refused a permit.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Denied(String);

impl std::fmt::Display for Denied {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.0)
    }
}

impl std::error::Error for Denied {}

/// A graph scope an engine operation names in its signature.
pub trait Need {
    const SCOPE: Scope;
}

/// A catalog scope an engine operation names in its signature.
pub trait CatalogNeed {
    const SCOPE: CatalogScope;
}

pub struct Read;
pub struct Write;
pub struct Lifecycle;
pub struct OntologyAdmin;
pub struct Erase;
pub struct GraphCreate;
pub struct Admin;

impl Need for Read {
    const SCOPE: Scope = Scope::Read;
}

impl Need for Write {
    const SCOPE: Scope = Scope::Write;
}

impl Need for Lifecycle {
    const SCOPE: Scope = Scope::Lifecycle;
}

impl Need for OntologyAdmin {
    const SCOPE: Scope = Scope::OntologyAdmin;
}

impl Need for Erase {
    const SCOPE: Scope = Scope::Erase;
}

impl CatalogNeed for GraphCreate {
    const SCOPE: CatalogScope = CatalogScope::GraphCreate;
}

impl CatalogNeed for Admin {
    const SCOPE: CatalogScope = CatalogScope::Admin;
}

/// Proof that an [`Access`] holds scope `N` on one graph. [`Access::permit`]
/// is its only constructor.
///
/// ```
/// use bfm_engine::core::access::{Access, GraphName, Permit, Read};
/// let access = Access::full("local");
/// let graph = GraphName::default();
/// let permit: Permit<'_, Read> = access.permit(&graph)?;
/// assert_eq!(permit.graph(), &graph);
/// # Ok::<(), bfm_engine::core::access::Denied>(())
/// ```
///
/// ```compile_fail,E0451
/// use std::marker::PhantomData;
/// use bfm_engine::core::access::{Access, GraphName, Permit, Read};
/// let access = Access::full("local");
/// let graph = GraphName::default();
/// let permit: Permit<'_, Read> = Permit { actor: &access.actor, graph: &graph, need: PhantomData };
/// ```
pub struct Permit<'a, N: Need> {
    actor: &'a Actor,
    graph: &'a GraphName,
    need: PhantomData<N>,
}

impl<'a, N: Need> Permit<'a, N> {
    #[must_use]
    pub fn actor(&self) -> &'a Actor {
        self.actor
    }

    #[must_use]
    pub fn graph(&self) -> &'a GraphName {
        self.graph
    }
}

impl<N: Need> Clone for Permit<'_, N> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<N: Need> Copy for Permit<'_, N> {}

/// Proof that an [`Access`] holds catalog scope `N`.
/// [`Access::catalog_permit`] is its only constructor.
///
/// ```compile_fail,E0451
/// use std::marker::PhantomData;
/// use bfm_engine::core::access::{Access, Admin, CatalogPermit};
/// let access = Access::full("local");
/// let permit: CatalogPermit<'_, Admin> = CatalogPermit { actor: &access.actor, need: PhantomData };
/// ```
pub struct CatalogPermit<'a, N: CatalogNeed> {
    actor: &'a Actor,
    need: PhantomData<N>,
}

impl<'a, N: CatalogNeed> CatalogPermit<'a, N> {
    #[must_use]
    pub fn actor(&self) -> &'a Actor {
        self.actor
    }
}

impl<N: CatalogNeed> Clone for CatalogPermit<'_, N> {
    fn clone(&self) -> Self {
        *self
    }
}

impl<N: CatalogNeed> Copy for CatalogPermit<'_, N> {}

/// What one credential resolved to: who acts and what they may do. Every
/// surface obtains one per request and passes permits drawn from it to the
/// engine.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Access {
    pub actor: Actor,
    pub grants: Grants,
    pub catalog: CatalogScopes,
    /// Whether the caller may act on behalf of another token.
    pub delegate: bool,
}

impl Access {
    /// Every graph scope on every graph, both catalog scopes and `delegate`:
    /// the access of a loopback caller under `auth_mode = "none"` and of an
    /// application that links the engine.
    #[must_use]
    pub fn full(principal: &str) -> Self {
        Self {
            actor: Actor {
                principal: principal.to_owned(),
                token: principal.to_owned(),
                on_behalf_of: None,
            },
            grants: Grants::new(Scopes::ALL, Vec::new()),
            catalog: CatalogScopes::ALL,
            delegate: true,
        }
    }

    /// # Errors
    ///
    /// Refuses when this access does not hold `scope` on `graph`, whether or
    /// not the graph exists.
    pub fn require(&self, scope: Scope, graph: &GraphName) -> Result<(), Denied> {
        if self.grants.on(graph).has(scope) {
            return Ok(());
        }
        Err(Denied(format!(
            "scope {} on graph {graph} is required",
            scope.as_str()
        )))
    }

    /// # Errors
    ///
    /// Refuses when this access does not hold catalog scope `scope`.
    pub fn require_catalog(&self, scope: CatalogScope) -> Result<(), Denied> {
        if self.catalog.has(scope) {
            return Ok(());
        }
        Err(Denied(format!(
            "catalog scope {} is required",
            scope.as_str()
        )))
    }

    /// # Errors
    ///
    /// As [`Access::require`] for scope `N`.
    pub fn permit<'a, N: Need>(&'a self, graph: &'a GraphName) -> Result<Permit<'a, N>, Denied> {
        self.require(N::SCOPE, graph)?;
        Ok(Permit {
            actor: &self.actor,
            graph,
            need: PhantomData,
        })
    }

    /// # Errors
    ///
    /// As [`Access::require_catalog`] for scope `N`.
    pub fn catalog_permit<N: CatalogNeed>(&self) -> Result<CatalogPermit<'_, N>, Denied> {
        self.require_catalog(N::SCOPE)?;
        Ok(CatalogPermit {
            actor: &self.actor,
            need: PhantomData,
        })
    }

    /// The access this caller has when it acts for `origin`: the scopes both
    /// hold now, no catalog scope and no further delegation.
    ///
    /// # Errors
    ///
    /// Refuses a caller without `delegate` and one that already acts on
    /// behalf of another.
    pub fn on_behalf(&self, origin: &Self) -> Result<Self, Denied> {
        if !self.delegate {
            return Err(Denied(
                "this token may not act on behalf of another".to_owned(),
            ));
        }
        if self.actor.on_behalf_of.is_some() {
            return Err(Denied(
                "a caller acting on behalf of another may not delegate again".to_owned(),
            ));
        }
        Ok(Self {
            actor: Actor {
                principal: self.actor.principal.clone(),
                token: self.actor.token.clone(),
                on_behalf_of: Some(origin.actor.origin()),
            },
            grants: self.grants.intersect(&origin.grants),
            catalog: CatalogScopes::default(),
            delegate: false,
        })
    }
}

/// Whether an account belongs to a person or to a program.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UserKind {
    User,
    Service,
}

impl UserKind {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::User => "user",
            Self::Service => "service",
        }
    }

    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "user" => Some(Self::User),
            "service" => Some(Self::Service),
            _ => None,
        }
    }
}

/// An account as the configuration declares it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct User {
    pub id: String,
    pub kind: UserKind,
    pub name: String,
    pub email: Option<String>,
    pub disabled: bool,
}

/// A bearer token as the configuration declares it: `hash` is
/// [`token_hash`] of the secret, which is never stored.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Token {
    pub id: String,
    pub user: String,
    pub hash: String,
    pub catalog: CatalogScopes,
    pub grants: Grants,
    pub revoked: bool,
    pub delegate: bool,
}

/// The account a presented token resolved to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caller {
    pub user: String,
    pub kind: UserKind,
    pub name: String,
    pub token: String,
    pub catalog: CatalogScopes,
    pub grants: Grants,
    pub delegate: bool,
}

impl Caller {
    /// Returns the access the caller's token resolves to, carrying
    /// `delegate` when the token allows acting on behalf of another.
    #[must_use]
    pub fn access(&self) -> Access {
        Access {
            actor: Actor {
                principal: self.user.clone(),
                token: self.token.clone(),
                on_behalf_of: None,
            },
            grants: self.grants.clone(),
            catalog: self.catalog,
            delegate: self.delegate,
        }
    }
}

/// The lowercase hex SHA-256 a bearer token is stored and looked up by.
#[must_use]
pub fn token_hash(token: &str) -> String {
    const HEX: [u8; 16] = *b"0123456789abcdef";
    let mut hex = String::with_capacity(64);
    for byte in Sha256::digest(token.as_bytes()) {
        hex.push(char::from(HEX[usize::from(byte >> 4)]));
        hex.push(char::from(HEX[usize::from(byte & 0x0f)]));
    }
    hex
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn reads_are_limited_to_the_exact_authorized_set() {
        let namespaces = ["alpha".to_owned(), "project-bob".to_owned()];
        let access = AccessContext {
            token_id: "token",
            read_namespaces: &namespaces,
            write_namespace: "alpha",
            capabilities: Capabilities { admin: false },
        };

        assert!(access.can_read("alpha"));
        assert!(access.can_read("project-bob"));
        assert!(!access.can_read("project-alice"));
    }

    #[test]
    fn writes_are_limited_to_the_resolved_namespace() {
        let namespaces = ["alpha".to_owned(), "beta".to_owned()];
        let access = AccessContext {
            token_id: "token",
            read_namespaces: &namespaces,
            write_namespace: "beta",
            capabilities: Capabilities { admin: false },
        };

        assert!(access.can_write("beta"));
        assert!(!access.can_write("alpha"));
        assert!(!access.can_write("project-bob"));
    }

    #[test]
    fn catalog_scopes_round_trip_through_their_bits() {
        let none = CatalogScopes::default();
        assert!(!none.has(CatalogScope::Admin));
        let admin = none.with(CatalogScope::Admin);
        assert_eq!(admin.bits(), 2);
        assert!(CatalogScopes::from_bits(admin.bits()).has(CatalogScope::Admin));
        assert!(!CatalogScopes::from_bits(1).has(CatalogScope::Admin));
        assert!(CatalogScopes::from_bits(1).has(CatalogScope::GraphCreate));
        assert!(!admin.has(CatalogScope::GraphCreate));
        assert_eq!(CatalogScope::parse("admin"), Some(CatalogScope::Admin));
        assert_eq!(
            CatalogScope::parse("graph-create"),
            Some(CatalogScope::GraphCreate)
        );
        assert_eq!(CatalogScope::parse("root"), None);
    }

    #[test]
    fn graph_scopes_are_independent_bits_with_stable_names() {
        assert_eq!(
            Scope::ALL.map(|scope| scope as u8),
            [1, 2, 4, 8, 16],
            "the bits are stored"
        );
        for scope in Scope::ALL {
            assert_eq!(Scope::parse(scope.as_str()), Some(scope));
            let only = Scopes::default().with(scope);
            for other in Scope::ALL {
                assert_eq!(only.has(other), other == scope, "{scope:?} {other:?}");
            }
        }
        assert_eq!(Scope::parse("admin"), None);
        assert_eq!(Scopes::ALL.bits(), 31);
        assert_eq!(Scopes::from_bits(255), Scopes::ALL);
        assert_eq!(
            Scopes::from_bits(18).names(),
            ["write", "erase"],
            "names follow the bit order"
        );
    }

    #[test]
    fn a_graph_name_has_the_schema_name_shape() {
        for name in ["default", "a", "team_2", &"a".repeat(63)] {
            assert!(GraphName::parse(name).is_some(), "{name}");
        }
        for name in ["", "*", "Team", "1a", "_a", "a-b", "a.b", &"a".repeat(64)] {
            assert!(GraphName::parse(name).is_none(), "{name}");
        }
        assert_eq!(GraphName::default().as_str(), "default");
    }

    fn graph(name: &str) -> GraphName {
        GraphName::parse(name).unwrap_or_else(|| panic!("{name} is a graph name"))
    }

    fn scopes(held: &[Scope]) -> Scopes {
        held.iter().copied().fold(Scopes::default(), Scopes::with)
    }

    fn token(principal: &str, grants: Grants) -> Access {
        Access {
            actor: Actor {
                principal: principal.to_owned(),
                token: format!("{principal}-token"),
                on_behalf_of: None,
            },
            grants,
            catalog: CatalogScopes::default(),
            delegate: false,
        }
    }

    #[test]
    fn a_grant_on_one_graph_gives_nothing_on_another() {
        let grants = Grants::new(
            scopes(&[Scope::Read]),
            vec![(graph("x"), scopes(&[Scope::Write, Scope::Erase]))],
        );
        assert_eq!(
            grants.on(&graph("x")),
            scopes(&[Scope::Read, Scope::Write, Scope::Erase])
        );
        assert_eq!(grants.on(&graph("y")), scopes(&[Scope::Read]));
        assert_eq!(grants.on(&graph("absent")), scopes(&[Scope::Read]));
        assert_eq!(
            grants.any(),
            scopes(&[Scope::Read, Scope::Write, Scope::Erase])
        );
        assert!(Grants::default().on(&graph("x")).is_empty());

        let access = token("ada", grants);
        assert!(access.permit::<Write>(&graph("x")).is_ok());
        assert!(access.permit::<Read>(&graph("y")).is_ok());
        let denied = access.permit::<Write>(&graph("y")).err();
        assert_eq!(
            denied.map(|d| d.to_string()).as_deref(),
            Some("scope write on graph y is required")
        );
        assert!(access.permit::<Lifecycle>(&graph("x")).is_err());
        assert!(access.permit::<OntologyAdmin>(&graph("x")).is_err());
        assert_eq!(
            access
                .catalog_permit::<Admin>()
                .err()
                .map(|d| d.to_string())
                .as_deref(),
            Some("catalog scope admin is required")
        );
    }

    #[test]
    fn full_access_passes_every_check_and_names_its_principal() {
        let access = Access::full("my-app");
        for name in ["default", "x", "made_later"] {
            let graph = graph(name);
            assert!(access.permit::<Read>(&graph).is_ok());
            assert!(access.permit::<Write>(&graph).is_ok());
            assert!(access.permit::<Lifecycle>(&graph).is_ok());
            assert!(access.permit::<OntologyAdmin>(&graph).is_ok());
            assert!(access.permit::<Erase>(&graph).is_ok());
        }
        assert!(access.catalog_permit::<Admin>().is_ok());
        assert!(access.catalog_permit::<GraphCreate>().is_ok());
        let graph = GraphName::default();
        let permit = access
            .permit::<Erase>(&graph)
            .unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(permit.actor().principal, "my-app");
        assert_eq!(permit.actor().token, "my-app");
        assert_eq!(permit.graph(), &graph);
    }

    #[test]
    fn acting_on_behalf_keeps_only_what_both_hold_and_names_both() {
        let worker = Access {
            actor: Actor {
                principal: WORKER.to_owned(),
                token: WORKER.to_owned(),
                on_behalf_of: None,
            },
            grants: Grants::new(
                scopes(&[Scope::Read, Scope::Write, Scope::Lifecycle]),
                Vec::new(),
            ),
            catalog: CatalogScopes::default(),
            delegate: true,
        };
        let mut origin = token(
            "ada",
            Grants::new(
                Scopes::default(),
                vec![(graph("x"), scopes(&[Scope::Write, Scope::Erase]))],
            ),
        );
        origin.catalog = CatalogScopes::ALL;
        let acting = worker.on_behalf(&origin).unwrap_or_else(|e| panic!("{e}"));
        assert_eq!(acting.grants.on(&graph("x")), scopes(&[Scope::Write]));
        assert!(acting.grants.on(&graph("y")).is_empty());
        assert!(acting.catalog_permit::<Admin>().is_err());
        assert!(!acting.delegate);
        assert_eq!(acting.actor.principal, WORKER);
        assert_eq!(
            acting.actor.on_behalf_of,
            Some(Origin {
                principal: "ada".to_owned(),
                token: "ada-token".to_owned()
            })
        );
        assert_eq!(acting.actor.origin().principal, "ada");
        assert_eq!(worker.actor.origin().principal, WORKER);

        assert!(acting.on_behalf(&origin).is_err(), "no second hop");
        assert!(origin.on_behalf(&worker).is_err(), "no delegate flag");
        let reduced = token("ada", Grants::default());
        let none = worker.on_behalf(&reduced).unwrap_or_else(|e| panic!("{e}"));
        assert!(none.permit::<Write>(&graph("x")).is_err());
    }

    #[test]
    fn a_token_hash_is_the_sha256_of_the_secret_in_lowercase_hex() {
        assert_eq!(
            token_hash("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
