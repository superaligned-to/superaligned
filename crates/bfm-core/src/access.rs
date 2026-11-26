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

/// A scope over the whole deployment rather than one graph. The discriminant
/// is the scope's bit in a [`CatalogScopes`] set.
#[repr(u8)]
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum CatalogScope {
    Admin = 2,
}

impl CatalogScope {
    #[must_use]
    pub const fn as_str(self) -> &'static str {
        match self {
            Self::Admin => "admin",
        }
    }

    #[must_use]
    pub fn parse(name: &str) -> Option<Self> {
        match name {
            "admin" => Some(Self::Admin),
            _ => None,
        }
    }
}

/// The catalog scopes one token holds, as the bit set `tokens.catalog` stores.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct CatalogScopes(u8);

impl CatalogScopes {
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
    pub revoked: bool,
}

/// The account a presented token resolved to.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Caller {
    pub user: String,
    pub kind: UserKind,
    pub name: String,
    pub token: String,
    pub catalog: CatalogScopes,
}

/// Ids the engine keeps for callers that hold no stored account.
pub const RESERVED_IDS: [&str; 2] = ["local", "worker"];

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
    use super::{AccessContext, Capabilities, CatalogScope, CatalogScopes, token_hash};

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
        assert_eq!(CatalogScope::parse("admin"), Some(CatalogScope::Admin));
        assert_eq!(CatalogScope::parse("root"), None);
    }

    #[test]
    fn a_token_hash_is_the_sha256_of_the_secret_in_lowercase_hex() {
        assert_eq!(
            token_hash("abc"),
            "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad"
        );
    }
}
