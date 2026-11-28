//! The accounts and bearer tokens a config declares for `auth_mode = "tokens"`:
//! their validators, their reader and their writer.

use std::collections::HashSet;

use crate::core::access::{
    CatalogScope, CatalogScopes, EVERY_GRAPH, Grants, GraphName, RESERVED_IDS, Scope, Scopes,
    Token, User, UserKind,
};
use serde_json::{Map, Value};

use super::validate::{issue, type_name};

const ID_MAX: usize = 64;
const ID_RULE: &str =
    "must be 1 to 64 lowercase letters, digits, '_' or '-', and not 'local' or 'worker'";
const TEXT_RULE: &str = "must be a non-empty string";
const FLAG_RULE: &str = "must be a boolean";
const USER_KEYS: [&str; 5] = ["id", "kind", "name", "email", "disabled"];
const TOKEN_KEYS: [&str; 7] = [
    "id", "user", "hash", "catalog", "grants", "revoked", "delegate",
];

fn is_id(val: &Value) -> bool {
    val.as_str().is_some_and(|id| {
        (1..=ID_MAX).contains(&id.len())
            && id
                .bytes()
                .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_' || b == b'-')
            && !RESERVED_IDS.contains(&id)
    })
}

fn is_text(val: &Value) -> bool {
    val.as_str().is_some_and(|text| !text.trim().is_empty())
}

fn is_hash(val: &Value) -> bool {
    val.as_str().is_some_and(|hash| {
        hash.len() == 64
            && hash
                .bytes()
                .all(|b| b.is_ascii_digit() || (b'a'..=b'f').contains(&b))
    })
}

fn is_catalog(val: &Value) -> bool {
    val.as_array().is_some_and(|names| {
        names
            .iter()
            .all(|name| name.as_str().and_then(CatalogScope::parse).is_some())
    })
}

fn scopes_of(val: &Value) -> Option<Scopes> {
    let names = val.as_array().filter(|names| !names.is_empty())?;
    names.iter().try_fold(Scopes::default(), |held, name| {
        Some(held.with(name.as_str().and_then(Scope::parse)?))
    })
}

fn is_grants(val: &Value) -> bool {
    val.as_object().is_some_and(|graphs| {
        graphs.iter().all(|(graph, held)| {
            (graph == EVERY_GRAPH || GraphName::parse(graph).is_some()) && scopes_of(held).is_some()
        })
    })
}

fn check(
    path: &mut Vec<String>,
    row: &Map<String, Value>,
    (key, required, rule): (&str, bool, &str),
    ok: impl Fn(&Value) -> bool,
    issues: &mut Vec<String>,
) {
    path.push(key.to_owned());
    match row.get(key) {
        None if required => issue(issues, path, "Required"),
        Some(val) if !ok(val) => issue(issues, path, rule),
        _ => {}
    }
    path.pop();
}

fn each_row<'a>(
    path: &mut Vec<String>,
    value: &'a Value,
    keys: &[&str],
    issues: &mut Vec<String>,
    mut row_of: impl FnMut(&mut Vec<String>, &'a Map<String, Value>, &mut Vec<String>),
) {
    let Value::Array(items) = value else {
        issue(
            issues,
            path,
            format!("Expected array, received {}", type_name(value)),
        );
        return;
    };
    for (idx, item) in items.iter().enumerate() {
        path.push(idx.to_string());
        match item {
            Value::Object(row) => {
                let unknown: Vec<String> = row
                    .keys()
                    .filter(|key| !keys.contains(&key.as_str()))
                    .map(|key| format!("'{key}'"))
                    .collect();
                if !unknown.is_empty() {
                    issue(
                        issues,
                        path,
                        format!("Unrecognized key(s) in object: {}", unknown.join(", ")),
                    );
                }
                row_of(path, row, issues);
            }
            other => issue(
                issues,
                path,
                format!("Expected object, received {}", type_name(other)),
            ),
        }
        path.pop();
    }
}

fn once<'a>(
    path: &mut Vec<String>,
    row: &'a Map<String, Value>,
    key: &str,
    seen: &mut HashSet<&'a str>,
    issues: &mut Vec<String>,
) {
    if let Some(val) = row.get(key).and_then(Value::as_str)
        && !seen.insert(val)
    {
        path.push(key.to_owned());
        issue(issues, path, "is declared twice");
        path.pop();
    }
}

pub(crate) fn validate_users(path: &mut Vec<String>, value: &Value, issues: &mut Vec<String>) {
    let mut ids = HashSet::new();
    each_row(path, value, &USER_KEYS, issues, |path, row, issues| {
        check(path, row, ("id", true, ID_RULE), is_id, issues);
        check(
            path,
            row,
            ("kind", false, "must be 'user' or 'service'"),
            |val| val.as_str().and_then(UserKind::parse).is_some(),
            issues,
        );
        check(path, row, ("name", true, TEXT_RULE), is_text, issues);
        check(path, row, ("email", false, TEXT_RULE), is_text, issues);
        check(
            path,
            row,
            ("disabled", false, FLAG_RULE),
            Value::is_boolean,
            issues,
        );
        once(path, row, "id", &mut ids, issues);
    });
}

pub(crate) fn validate_tokens(path: &mut Vec<String>, value: &Value, issues: &mut Vec<String>) {
    let (mut ids, mut hashes) = (HashSet::new(), HashSet::new());
    each_row(path, value, &TOKEN_KEYS, issues, |path, row, issues| {
        check(path, row, ("id", true, ID_RULE), is_id, issues);
        check(path, row, ("user", true, ID_RULE), is_id, issues);
        check(
            path,
            row,
            (
                "hash",
                true,
                "must be the SHA-256 of the token as 64 lowercase hex characters",
            ),
            is_hash,
            issues,
        );
        check(
            path,
            row,
            (
                "catalog",
                false,
                "must be a list of catalog scopes: 'admin', 'graph-create'",
            ),
            is_catalog,
            issues,
        );
        check(
            path,
            row,
            (
                "grants",
                false,
                "must map a graph name or '*' to a non-empty list of scopes: 'read', 'write', 'lifecycle', 'ontology-admin', 'erase'",
            ),
            is_grants,
            issues,
        );
        check(
            path,
            row,
            ("revoked", false, FLAG_RULE),
            Value::is_boolean,
            issues,
        );
        check(
            path,
            row,
            ("delegate", false, FLAG_RULE),
            Value::is_boolean,
            issues,
        );
        once(path, row, "id", &mut ids, issues);
        once(path, row, "hash", &mut hashes, issues);
    });
}

fn rows<'a>(object: &'a Map<String, Value>, key: &str) -> impl Iterator<Item = &'a Value> {
    object
        .get(key)
        .and_then(Value::as_array)
        .into_iter()
        .flatten()
}

fn text(row: &Value, key: &str) -> String {
    row.get(key)
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_owned()
}

fn flag(row: &Value, key: &str) -> bool {
    row.get(key).and_then(Value::as_bool).unwrap_or(false)
}

pub(super) fn users_of(object: &Map<String, Value>) -> Vec<User> {
    rows(object, "users")
        .map(|row| User {
            id: text(row, "id"),
            kind: row
                .get("kind")
                .and_then(Value::as_str)
                .and_then(UserKind::parse)
                .unwrap_or(UserKind::User),
            name: text(row, "name"),
            email: row.get("email").and_then(Value::as_str).map(str::to_owned),
            disabled: flag(row, "disabled"),
        })
        .collect()
}

pub(super) fn tokens_of(object: &Map<String, Value>) -> Vec<Token> {
    rows(object, "tokens")
        .map(|row| Token {
            id: text(row, "id"),
            user: text(row, "user"),
            hash: text(row, "hash"),
            catalog: row
                .get("catalog")
                .and_then(Value::as_array)
                .into_iter()
                .flatten()
                .filter_map(|name| name.as_str().and_then(CatalogScope::parse))
                .fold(CatalogScopes::default(), CatalogScopes::with),
            grants: grants_of(row.get("grants")),
            revoked: flag(row, "revoked"),
            delegate: flag(row, "delegate"),
        })
        .collect()
}

fn grants_of(val: Option<&Value>) -> Grants {
    let mut all = Scopes::default();
    let mut named = Vec::new();
    for (graph, held) in val.and_then(Value::as_object).into_iter().flatten() {
        let held = scopes_of(held).unwrap_or_default();
        match GraphName::parse(graph) {
            Some(name) => named.push((name, held)),
            None if graph == EVERY_GRAPH => all = held,
            None => {}
        }
    }
    Grants::new(all, named)
}

fn names(held: Scopes) -> Value {
    Value::Array(
        held.names()
            .into_iter()
            .map(|name| Value::String(name.to_owned()))
            .collect(),
    )
}

fn grants_json(grants: &Grants) -> Value {
    let every = (!grants.all().is_empty()).then(|| (EVERY_GRAPH.to_owned(), names(grants.all())));
    let named = grants
        .named()
        .iter()
        .map(|(graph, held)| (graph.as_str().to_owned(), names(*held)));
    Value::Object(every.into_iter().chain(named).collect())
}

fn row(fields: Vec<(&str, Value)>) -> Value {
    Value::Object(fields.into_iter().map(|(k, v)| (k.to_owned(), v)).collect())
}

pub(super) fn users_json(users: &[User]) -> Value {
    Value::Array(
        users
            .iter()
            .map(|u| {
                let mut fields = vec![
                    ("id", Value::String(u.id.clone())),
                    ("kind", Value::String(u.kind.as_str().to_owned())),
                    ("name", Value::String(u.name.clone())),
                ];
                if let Some(email) = &u.email {
                    fields.push(("email", Value::String(email.clone())));
                }
                fields.push(("disabled", Value::Bool(u.disabled)));
                row(fields)
            })
            .collect(),
    )
}

pub(super) fn tokens_json(tokens: &[Token]) -> Value {
    Value::Array(
        tokens
            .iter()
            .map(|t| {
                let catalog = CatalogScope::ALL
                    .into_iter()
                    .filter(|scope| t.catalog.has(*scope))
                    .map(|scope| Value::String(scope.as_str().to_owned()))
                    .collect();
                row(vec![
                    ("id", Value::String(t.id.clone())),
                    ("user", Value::String(t.user.clone())),
                    ("hash", Value::String(t.hash.clone())),
                    ("catalog", Value::Array(catalog)),
                    ("grants", grants_json(&t.grants)),
                    ("revoked", Value::Bool(t.revoked)),
                    ("delegate", Value::Bool(t.delegate)),
                ])
            })
            .collect(),
    )
}

pub(super) fn unowned_token(users: &[User], tokens: &[Token]) -> Option<String> {
    tokens
        .iter()
        .find(|t| !users.iter().any(|u| u.id == t.user))
        .map(|t| {
            format!(
                "token {} names user {}, which users does not declare",
                t.id, t.user
            )
        })
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    fn issues_of(value: &Value, tokens: bool) -> Vec<String> {
        let mut issues = Vec::new();
        let mut path = vec![if tokens { "tokens" } else { "users" }.to_owned()];
        if tokens {
            validate_tokens(&mut path, value, &mut issues);
        } else {
            validate_users(&mut path, value, &mut issues);
        }
        issues
    }

    const HASH: &str = "ba7816bf8f01cfea414140de5dae2223b00361a396177a9cb410ff61f20015ad";

    #[test]
    fn well_formed_rows_pass_and_read_back() {
        let object = json!({
            "users": [
                {"id": "ada", "name": "Ada", "email": "ada@example.com"},
                {"id": "ci-bot", "kind": "service", "name": "CI", "disabled": true}
            ],
            "tokens": [
                {"id": "ada-laptop", "user": "ada", "hash": HASH, "catalog": ["admin"]},
                {
                    "id": "ci", "user": "ci-bot", "hash": HASH.replace('b', "c"), "revoked": true,
                    "delegate": true,
                    "catalog": ["graph-create"],
                    "grants": {"*": ["read"], "default": ["write", "lifecycle"], "notes": ["erase"]}
                }
            ]
        });
        assert_eq!(issues_of(&object["users"], false), Vec::<String>::new());
        assert_eq!(issues_of(&object["tokens"], true), Vec::<String>::new());
        let object = object.as_object().cloned().unwrap_or_default();
        let (users, tokens) = (users_of(&object), tokens_of(&object));
        assert_eq!(users[0].kind, UserKind::User);
        assert_eq!(users[0].email.as_deref(), Some("ada@example.com"));
        assert!(users[1].disabled && users[1].kind == UserKind::Service);
        assert!(
            tokens[0].catalog.has(CatalogScope::Admin) && !tokens[0].revoked && !tokens[0].delegate
        );
        assert!(
            !tokens[1].catalog.has(CatalogScope::Admin) && tokens[1].revoked && tokens[1].delegate
        );
        assert!(tokens[1].catalog.has(CatalogScope::GraphCreate));
        assert_eq!(tokens[0].grants, Grants::default());
        let on = |graph: &str| {
            let name = GraphName::parse(graph).unwrap_or_else(|| panic!("{graph}"));
            tokens[1].grants.on(&name).names()
        };
        assert_eq!(on("default"), ["read", "write", "lifecycle"]);
        assert_eq!(on("notes"), ["read", "erase"]);
        assert_eq!(on("other"), ["read"]);
        assert_eq!(unowned_token(&users, &tokens), None);
        let written: Map<String, Value> = [
            ("users".to_owned(), users_json(&users)),
            ("tokens".to_owned(), tokens_json(&tokens)),
        ]
        .into_iter()
        .collect();
        assert_eq!(users_of(&written), users);
        assert_eq!(tokens_of(&written), tokens);
    }

    #[test]
    fn malformed_rows_are_named_by_path_without_their_values() {
        let users = json!([
            {"id": "Ada", "name": "Ada"},
            {"id": "local", "name": "x"},
            {"id": "bob", "name": " ", "kind": "robot", "disabled": "yes", "admin": true},
            {"id": "bob", "name": "Bob"},
            "carol"
        ]);
        let found = issues_of(&users, false).join("\n");
        for want in [
            "users.0.id: must be 1 to 64",
            "users.1.id: must be 1 to 64",
            "users.2: Unrecognized key(s) in object: 'admin'",
            "users.2.kind: must be 'user' or 'service'",
            "users.2.name: must be a non-empty string",
            "users.2.disabled: must be a boolean",
            "users.3.id: is declared twice",
            "users.4: Expected object, received string",
        ] {
            assert!(found.contains(want), "{want} is missing from:\n{found}");
        }

        let secret = "not-a-hash-but-a-pasted-secret";
        let tokens = json!([
            {"id": "t1", "user": "ada", "hash": secret},
            {"id": "t2", "hash": HASH, "catalog": ["root"]},
            {"id": "t2", "user": "ada", "hash": HASH, "revoked": 1, "delegate": "yes"},
            {"id": "t3", "user": "ada", "hash": HASH.replace('b', "c"), "grants": {"default": ["admin"]}},
            {"id": "t4", "user": "ada", "hash": HASH.replace('b', "d"), "grants": {"Default": ["read"]}},
            {"id": "t5", "user": "ada", "hash": HASH.replace('b', "e"), "grants": {"default": []}},
            {"id": "t6", "user": "ada", "hash": HASH.replace('b', "f"), "grants": ["read"]}
        ]);
        let found = issues_of(&tokens, true).join("\n");
        for want in [
            "tokens.0.hash: must be the SHA-256 of the token",
            "tokens.1.user: Required",
            "tokens.1.catalog: must be a list of catalog scopes",
            "tokens.2.revoked: must be a boolean",
            "tokens.2.delegate: must be a boolean",
            "tokens.2.id: is declared twice",
            "tokens.2.hash: is declared twice",
            "tokens.3.grants: must map a graph name or '*'",
            "tokens.4.grants: must map a graph name or '*'",
            "tokens.5.grants: must map a graph name or '*'",
            "tokens.6.grants: must map a graph name or '*'",
        ] {
            assert!(found.contains(want), "{want} is missing from:\n{found}");
        }
        assert!(!found.contains(secret), "{found}");
        assert!(!found.contains(HASH), "{found}");
        assert!(issues_of(&json!("x"), true)[0].contains("Expected array"));
    }

    #[test]
    fn a_token_must_name_a_declared_user() {
        let object = json!({
            "users": [{"id": "ada", "name": "Ada"}],
            "tokens": [{"id": "t1", "user": "bob", "hash": HASH}]
        });
        let object = object.as_object().cloned().unwrap_or_default();
        assert_eq!(
            unowned_token(&users_of(&object), &tokens_of(&object)).as_deref(),
            Some("token t1 names user bob, which users does not declare")
        );
    }
}
